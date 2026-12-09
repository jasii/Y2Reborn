//! One authenticated Plezy Remote connection: the `challenge`/`auth` handshake and the
//! AES-256-GCM command channel (Plezy's `joinSessionWithContexts` and `sendCommand`).

use super::crypto::{self, Key, Transcript, DIRECTION_CLIENT, DIRECTION_HOST};
use super::identity::{Identity, CLIENT_IDENTIFIER};
use super::ws::{Message, WebSocket};
use super::{Error, Host, WIRE_DEVICE_INFO, WIRE_DISCONNECT, WIRE_PING, WIRE_PONG};
use serde::Deserialize;
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Plezy's host drops a connection that has not authenticated in 10 s.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Plezy's `pingInterval`.
const PING_EVERY: Duration = Duration::from_secs(5);
/// How long `pump` waits for a frame.
const PUMP_WAIT: Duration = Duration::from_millis(20);
/// Plezy's platform names are Flutter's; the Y2 runs Linux.
pub const PLATFORM: &str = "linux";

#[derive(Deserialize)]
struct Challenge {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    nonce: String,
    #[serde(rename = "hostClientId", default)]
    host_client_id: String,
    #[serde(rename = "authContexts", default)]
    auth_contexts: Vec<ChallengeContext>,
}

#[derive(Deserialize)]
struct ChallengeContext {
    #[serde(default)]
    id: String,
    #[serde(rename = "hostClientId", default)]
    host_client_id: String,
}

#[derive(Deserialize)]
struct Typed {
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Deserialize)]
struct Command {
    #[serde(default)]
    t: i64,
}

/// The `auth` reply to a host's `challenge` text and the host nonce it carried.
pub struct AuthReply {
    pub message: String,
    pub host_nonce: Vec<u8>,
}

/// Answer `challenge` as Plezy's remote does: pick this identity's context, check the host id
/// the beacon announced, and sign the transcript.
pub fn answer_challenge(
    challenge: &str,
    identity: &Identity,
    expected_host_id: &str,
    device_name: &str,
    client_nonce: &[u8],
) -> Result<AuthReply, Error> {
    let c: Challenge =
        serde_json::from_str(challenge).map_err(|e| Error::Protocol(e.to_string()))?;
    if c.kind == "authFailed" {
        return Err(Error::AuthFailed);
    }
    if c.kind != "challenge" {
        return Err(Error::Protocol(format!(
            "expected challenge, got {}",
            c.kind
        )));
    }
    let host_nonce = openssl::base64::decode_block(&c.nonce)
        .map_err(|_| Error::Protocol("bad challenge nonce".into()))?;
    let host_client_id = if c.auth_contexts.is_empty() {
        c.host_client_id
    } else {
        let ctx = c
            .auth_contexts
            .into_iter()
            .find(|x| x.id == identity.context_id && !x.host_client_id.is_empty())
            .ok_or(Error::WrongHome)?;
        ctx.host_client_id
    };
    if !expected_host_id.is_empty() && host_client_id != expected_host_id {
        return Err(Error::WrongHome);
    }
    let tag = crypto::auth_tag(
        &identity.home_secret,
        &Transcript {
            host_nonce: &host_nonce,
            client_nonce,
            host_client_id: &host_client_id,
            user_uuid: &identity.user_uuid,
            client_identifier: CLIENT_IDENTIFIER,
            device_name,
            platform: PLATFORM,
        },
    )?;
    let message = json!({
        "type": "auth",
        "authContextId": identity.context_id,
        "clientNonce": openssl::base64::encode_block(client_nonce),
        "userUUID": identity.user_uuid,
        "clientIdentifier": CLIENT_IDENTIFIER,
        "deviceName": device_name,
        "platform": PLATFORM,
        "authTag": tag,
    })
    .to_string();
    Ok(AuthReply {
        message,
        host_nonce,
    })
}

/// Counter-nonce AES-GCM framing; each direction counts its own messages from 0.
pub struct Cipher {
    key: Key,
    send: u64,
    recv: u64,
}

impl Cipher {
    pub fn new(key: Key) -> Self {
        Self {
            key,
            send: 0,
            recv: 0,
        }
    }

    pub fn seal(&mut self, plaintext: &str) -> Result<Vec<u8>, Error> {
        let nonce = crypto::frame_nonce(DIRECTION_CLIENT, self.send);
        self.send += 1;
        crypto::seal(&self.key, &nonce, plaintext.as_bytes())
    }

    /// Decrypt a host frame; the counter advances only on success, as Plezy's.
    pub fn open(&mut self, data: &[u8]) -> Result<String, Error> {
        let nonce = crypto::frame_nonce(DIRECTION_HOST, self.recv);
        let plain = crypto::open(&self.key, &nonce, data)?;
        self.recv += 1;
        String::from_utf8(plain).map_err(|_| Error::Protocol("frame is not UTF-8".into()))
    }
}

pub struct Session {
    ws: WebSocket,
    cipher: Cipher,
    last_ping: Instant,
    pub host_name: String,
}

fn addresses(host: &Host) -> Vec<SocketAddr> {
    host.ips
        .iter()
        .filter_map(|ip| ip.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, host.port))
        .collect()
}

impl Session {
    /// Connect to the first of the host's addresses that answers and authenticate once.
    pub fn connect(host: &Host, identity: &Identity, device_name: &str) -> Result<Self, Error> {
        let mut last = Error::Network("Plezy host has no address".into());
        for addr in addresses(host) {
            match WebSocket::connect(addr, CONNECT_TIMEOUT) {
                Ok(ws) => return Self::authenticate(ws, host, identity, device_name),
                Err(e @ Error::LockedOut) => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn authenticate(
        mut ws: WebSocket,
        host: &Host,
        identity: &Identity,
        device_name: &str,
    ) -> Result<Self, Error> {
        let deadline = Instant::now() + AUTH_TIMEOUT;
        let challenge = match next_message(&mut ws, deadline)? {
            Message::Text(text) => text,
            Message::Binary(_) => return Err(Error::Protocol("binary before auth".into())),
            Message::Close(code) => return Err(close_error(code)),
        };
        let client_nonce = crypto::random_nonce()?;
        let reply = answer_challenge(
            &challenge,
            identity,
            &host.client_id,
            device_name,
            &client_nonce,
        )?;
        ws.send_text(&reply.message)?;
        let key = crypto::session_key(&identity.home_secret, &reply.host_nonce, &client_nonce)?;
        let mut cipher = Cipher::new(key);
        let result = match next_message(&mut ws, deadline)? {
            Message::Binary(data) => cipher.open(&data)?,
            Message::Text(text) => text,
            Message::Close(code) => return Err(close_error(code)),
        };
        let kind = serde_json::from_str::<Typed>(&result)
            .map(|t| t.kind)
            .unwrap_or_default();
        if kind != "authSuccess" {
            return Err(Error::AuthFailed);
        }
        ws.set_read_timeout(PUMP_WAIT)?;
        let mut session = Self {
            ws,
            cipher,
            last_ping: Instant::now(),
            host_name: host.name.clone(),
        };
        let info = json!({"t": WIRE_DEVICE_INFO, "d": {
            "id": super::identity::CLIENT_IDENTIFIER,
            "name": device_name,
            "platform": PLATFORM,
            "role": "remote",
        }});
        session.send_json(&info.to_string())?;
        Ok(session)
    }

    fn send_json(&mut self, text: &str) -> Result<(), Error> {
        let frame = self.cipher.seal(text)?;
        self.ws.send_binary(&frame)
    }

    pub fn send(&mut self, wire: u8) -> Result<(), Error> {
        self.send_json(&json!({ "t": wire }).to_string())
    }

    /// Read what the host sent (acks, pongs, state), answer pings, keep the link alive.
    /// Errs when the connection ended.
    pub fn pump(&mut self) -> Result<(), Error> {
        if self.last_ping.elapsed() >= PING_EVERY {
            self.last_ping = Instant::now();
            self.send(WIRE_PING)?;
        }
        while let Some(message) = self.ws.recv()? {
            let data = match message {
                Message::Binary(data) => data,
                Message::Text(text) => text.into_bytes(),
                Message::Close(code) => return Err(close_error(code)),
            };
            let text = self.cipher.open(&data)?;
            let t = serde_json::from_str::<Command>(&text).map_or(-1, |c| c.t);
            if t == i64::from(WIRE_PING) {
                self.send(WIRE_PONG)?;
            } else if t == i64::from(WIRE_DISCONNECT) {
                return Err(Error::Closed);
            }
        }
        Ok(())
    }

    pub fn close(mut self) {
        let _ = self.send(WIRE_DISCONNECT);
        self.ws.close();
    }
}

fn next_message(ws: &mut WebSocket, deadline: Instant) -> Result<Message, Error> {
    loop {
        if let Some(message) = ws.recv()? {
            return Ok(message);
        }
        if Instant::now() > deadline {
            return Err(Error::Protocol("Plezy did not answer".into()));
        }
    }
}

/// Plezy closes with 4003 on a refused sign-in, 4001 on an auth timeout.
fn close_error(code: Option<u16>) -> Error {
    match code {
        Some(4003) => Error::AuthFailed,
        _ => Error::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        let home = crypto::plex_home_secret(12345, "ABCdef-0123").expect("home");
        Identity::new("plex", home, "uuid-1".into()).expect("identity")
    }

    fn challenge(ctx: &str) -> String {
        let nonce = openssl::base64::encode_block(&[1u8; 32]);
        format!(
            r#"{{"type":"challenge","nonce":"{nonce}","hostClientId":"host-1",
"authContexts":[{{"id":"{ctx}","hostClientId":"host-1"}}]}}"#
        )
    }

    #[test]
    fn answers_challenge_with_dart_transcript() {
        let id = identity();
        let reply = answer_challenge(&challenge(&id.context_id), &id, "host-1", "Y2", &[2u8; 32])
            .expect("reply");
        assert_eq!(reply.host_nonce, vec![1u8; 32]);
        let v: serde_json::Value = serde_json::from_str(&reply.message).expect("json");
        let expected = crypto::auth_tag(
            &id.home_secret,
            &Transcript {
                host_nonce: &[1u8; 32],
                client_nonce: &[2u8; 32],
                host_client_id: "host-1",
                user_uuid: "uuid-1",
                client_identifier: CLIENT_IDENTIFIER,
                device_name: "Y2",
                platform: PLATFORM,
            },
        )
        .expect("tag");
        assert_eq!(
            v.get("authTag").and_then(|x| x.as_str()),
            Some(expected.as_str())
        );
        assert_eq!(v.get("type").and_then(|x| x.as_str()), Some("auth"));
    }

    #[test]
    fn other_home_or_host_is_refused_before_signing() {
        let id = identity();
        let other = answer_challenge(&challenge("v1.other"), &id, "host-1", "Y2", &[2u8; 32]);
        assert!(matches!(other, Err(Error::WrongHome)));
        let moved = answer_challenge(&challenge(&id.context_id), &id, "host-2", "Y2", &[2u8; 32]);
        assert!(matches!(moved, Err(Error::WrongHome)));
        let failed = answer_challenge(r#"{"type":"authFailed"}"#, &id, "", "Y2", &[2u8; 32]);
        assert!(matches!(failed, Err(Error::AuthFailed)));
    }

    #[test]
    fn cipher_counts_each_direction() {
        let key = [7u8; 32];
        let mut c = Cipher::new(key);
        let first = c.seal("a").expect("seal");
        let second = c.seal("a").expect("seal");
        assert_ne!(first, second, "counter changes the nonce");
        let host0 = crypto::seal(&key, &crypto::frame_nonce(DIRECTION_HOST, 0), b"x").expect("s");
        let host1 = crypto::seal(&key, &crypto::frame_nonce(DIRECTION_HOST, 1), b"y").expect("s");
        assert!(c.open(&host1).is_err(), "out of order frame refused");
        assert_eq!(c.open(&host0).expect("open"), "x");
        assert_eq!(c.open(&host1).expect("open"), "y");
    }
}
