//! Plezy Remote: this player as a remote for Plezy (github.com/edde746/plezy) with Plezy's own
//! companion protocol (`lib/services/companion_remote/`), not Plex Companion.
//!
//! Plezy hosts broadcast JSON beacons to UDP 48633 every 3 s, signed with a discovery key that
//! only members of the same Plex Home (or Jellyfin server user) can derive. The remote opens
//! `ws://<ip>:<port>/ws`, answers the host's plaintext `challenge` with an HMAC `auth` tag, and
//! from then on every message is AES-256-GCM in a binary frame with counter nonces.
//! Five failed sign-ins lock this player's IP out for 30 s on the host, so a failure is never
//! retried automatically.

mod crypto;
mod identity;
mod session;
mod ws;

pub use identity::{load_identities, Identity};
pub use session::Session;

use crate::plezy_remote::crypto::{BeaconFields, Key};
use reborn_core::video_cast::{PlezyCommand, PlezyHost};
use serde::Deserialize;
use std::net::UdpSocket;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DISCOVERY_PORT: u16 = 48633;
/// A host not heard for this long is dropped (Plezy's `_staleTimeoutSeconds`).
const STALE_AFTER: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Network(String),
    Protocol(String),
    Crypto(String),
    /// Neither Plex nor Jellyfin is signed in.
    SignInRequired,
    /// Plex answered without a Home admin: Plezy Remote needs a Plex Home.
    NoPlexHome,
    /// The host does not share this account's identity.
    WrongHome,
    /// The host refused the auth tag.
    AuthFailed,
    /// The host answered HTTP 429: too many failed tries from this IP (30 s).
    LockedOut,
    Closed,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(s) => write!(f, "Network: {s}"),
            Self::Protocol(s) => write!(f, "Plezy protocol: {s}"),
            Self::Crypto(s) => write!(f, "Crypto: {s}"),
            Self::SignInRequired => f.write_str("Sign in to Plex or Jellyfin first"),
            Self::NoPlexHome => f.write_str("Plezy Remote needs a Plex Home"),
            Self::WrongHome => f.write_str("This Plezy uses a different account"),
            Self::AuthFailed => f.write_str("Plezy refused the sign-in"),
            Self::LockedOut => f.write_str("Too many tries; wait 30 seconds"),
            Self::Closed => f.write_str("Plezy closed the connection"),
        }
    }
}

/// Plezy's `RemoteCommandType` index (the enum is serialized by position, `t`).
pub fn wire_index(command: PlezyCommand) -> u8 {
    match command {
        PlezyCommand::DpadUp => 0,
        PlezyCommand::DpadDown => 1,
        PlezyCommand::DpadLeft => 2,
        PlezyCommand::DpadRight => 3,
        PlezyCommand::Select => 4,
        PlezyCommand::Back => 5,
        PlezyCommand::PlayPause => 9,
        PlezyCommand::SeekForward => 11,
        PlezyCommand::SeekBackward => 12,
        PlezyCommand::VolumeUp => 17,
        PlezyCommand::VolumeDown => 18,
        PlezyCommand::TabNext => 21,
        PlezyCommand::TabPrevious => 22,
        PlezyCommand::Home => 28,
    }
}

const WIRE_PING: u8 = 34;
const WIRE_PONG: u8 = 35;
const WIRE_DEVICE_INFO: u8 = 36;
const WIRE_DISCONNECT: u8 = 37;

/// A host whose beacon verified, with the identity that verified it.
#[derive(Clone, Debug)]
pub struct Host {
    pub client_id: String,
    pub name: String,
    pub platform: String,
    pub port: u16,
    /// Sorted, as Plezy stores them after verification.
    pub ips: Vec<String>,
    /// Index into the identity list.
    pub identity: usize,
    pub last_seen: Instant,
}

impl Host {
    pub fn summary(&self) -> PlezyHost {
        PlezyHost {
            id: self.client_id.clone(),
            name: self.name.clone(),
            platform: self.platform.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Beacon {
    #[serde(default)]
    app: String,
    #[serde(default)]
    v: i64,
    #[serde(default)]
    home_hash: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    port: i64,
    #[serde(default)]
    ips: Vec<String>,
    #[serde(default)]
    hmac: String,
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The host a beacon describes when it verifies with one of `keys` (discovery keys): the
/// HMAC over the canonical fields first, then the rotating home tag (±1 window).
pub fn verify_beacon(packet: &[u8], keys: &[Key], now_secs: u64) -> Option<Host> {
    let b: Beacon = serde_json::from_slice(packet).ok()?;
    if b.app != "plezy" {
        return None;
    }
    let fields = BeaconFields {
        version: b.v,
        home_hash: &b.home_hash,
        name: &b.name,
        platform: &b.platform,
        client_id: &b.client_id,
        port: b.port,
        ips: &b.ips,
    };
    let identity = keys.iter().position(|key| {
        crypto::beacon_hmac(key, &fields).is_ok_and(|h| crypto::constant_time_eq(&h, &b.hmac))
            && crypto::matches_discovery_tag(&b.home_hash, key, now_secs)
    })?;
    let port = u16::try_from(b.port).ok().filter(|p| *p != 0)?;
    let mut ips = b.ips;
    ips.sort();
    Some(Host {
        client_id: b.client_id,
        name: b.name,
        platform: b.platform,
        port,
        ips,
        identity,
        last_seen: Instant::now(),
    })
}

/// UDP beacon listener on 48633.
pub struct Listener {
    socket: UdpSocket,
}

impl Listener {
    pub fn bind() -> Result<Self, Error> {
        let socket = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT))
            .map_err(|e| Error::Network(format!("listen on UDP {DISCOVERY_PORT}: {e}")))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| Error::Network(e.to_string()))?;
        Ok(Self { socket })
    }

    /// Read every queued beacon into `hosts`, drop stale ones; true when the list changed.
    pub fn poll(&self, identities: &[Identity], hosts: &mut Vec<Host>) -> bool {
        let keys: Vec<Key> = identities.iter().map(|i| i.discovery_key).collect();
        let now = unix_now();
        let mut changed = false;
        let mut buf = [0u8; 2048];
        while let Ok((n, _)) = self.socket.recv_from(&mut buf) {
            let Some(host) = verify_beacon(&buf[..n], &keys, now) else {
                continue;
            };
            changed |= merge_host(hosts, host);
        }
        let before = hosts.len();
        hosts.retain(|h| h.last_seen.elapsed() <= STALE_AFTER);
        changed || hosts.len() != before
    }
}

/// Insert or refresh `host`; true when something the UI shows changed.
fn merge_host(hosts: &mut Vec<Host>, host: Host) -> bool {
    match hosts.iter_mut().find(|h| h.client_id == host.client_id) {
        Some(existing) => {
            let changed = existing.name != host.name || existing.platform != host.platform;
            *existing = host;
            changed
        }
        None => {
            hosts.push(host);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_beacon(key: &Key, now: u64) -> String {
        let tag = crypto::discovery_tag(key, now / 300).expect("tag");
        let ips = vec!["192.168.1.5".to_owned(), "10.0.0.2".to_owned()];
        let fields = BeaconFields {
            version: 1,
            home_hash: &tag,
            name: "TV",
            platform: "android",
            client_id: "host-1",
            port: 48632,
            ips: &ips,
        };
        let hmac = crypto::beacon_hmac(key, &fields).expect("hmac");
        format!(
            r#"{{"app":"plezy","v":1,"homeHash":"{tag}","name":"TV","platform":"android",
"clientId":"host-1","port":48632,"ips":["192.168.1.5","10.0.0.2"],"hmac":"{hmac}"}}"#
        )
    }

    #[test]
    fn verifies_beacon_of_own_home_only() {
        let home = crypto::plex_home_secret(1, "admin").expect("home");
        let other = crypto::plex_home_secret(2, "admin").expect("other");
        let key = crypto::discovery_key(&home).expect("key");
        let other_key = crypto::discovery_key(&other).expect("key");
        let now = 1_700_000_000;
        let packet = sample_beacon(&key, now);
        let host = verify_beacon(packet.as_bytes(), &[other_key, key], now).expect("host");
        assert_eq!(host.identity, 1);
        assert_eq!(host.ips, vec!["10.0.0.2", "192.168.1.5"]);
        assert_eq!(host.port, 48632);
        assert!(verify_beacon(packet.as_bytes(), &[other_key], now).is_none());
        assert!(verify_beacon(packet.as_bytes(), &[key], now + 900).is_none());
        let tampered = packet.replace("\"TV\"", "\"PC\"");
        assert!(verify_beacon(tampered.as_bytes(), &[key], now).is_none());
    }

    #[test]
    fn wire_indices_follow_plezy_enum_order() {
        assert_eq!(wire_index(PlezyCommand::Select), 4);
        assert_eq!(wire_index(PlezyCommand::PlayPause), 9);
        assert_eq!(wire_index(PlezyCommand::TabNext), 21);
        assert_eq!(wire_index(PlezyCommand::Home), 28);
        assert_eq!((WIRE_PING, WIRE_DEVICE_INFO), (34, 36));
    }
}
