//! Which of a Plex server's connections to use: local first, then remote, then relay, each
//! probed with `GET /identity` and the server token.

use super::{trim_slash, Credentials};
use crate::curl_exchange;
use serde::{Deserialize, Serialize};

/// Seconds a LAN address has to answer before the next one is tried.
const LOCAL_TIMEOUT_SECONDS: u32 = 2;
/// Seconds a remote or relay address has to answer.
const REMOTE_TIMEOUT_SECONDS: u32 = 6;
/// Largest `/identity` reply read.
const IDENTITY_MAX_BYTES: usize = 64 * 1024;

/// One way to reach a server, as plex.tv's resources list gives it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub uri: String,
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub relay: bool,
}

/// How the address in use reaches the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// Not probed yet (or no probe answered).
    #[default]
    Unknown,
    Local,
    Remote,
    Relay,
}

impl Reach {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "",
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Relay => "Relay",
        }
    }

    fn of(connection: &Connection) -> Self {
        if connection.relay {
            Self::Relay
        } else if connection.local {
            Self::Local
        } else {
            Self::Remote
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Local => 0,
            Self::Unknown | Self::Remote => 1,
            Self::Relay => 2,
        }
    }
}

/// A typed address (`Plex.json` or the manual form) with no plex.tv flags: a private IPv4
/// or `.local` host is taken as local.
fn guess_reach(url: &str) -> Reach {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', ':']).next().unwrap_or(rest);
    let octets: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
    let private = match octets.as_slice() {
        [10, _, _, _] | [127, _, _, _] | [192, 168, _, _] => true,
        [172, b, _, _] => (16..=31).contains(b),
        _ => host.ends_with(".local") || host == "localhost",
    };
    if private {
        Reach::Local
    } else {
        Reach::Unknown
    }
}

/// Every address to try, in probe order: local, remote, relay; the typed URL and alternate
/// URL join the list where their kind puts them, unless plex.tv already lists them.
pub(crate) fn candidates(creds: &Credentials) -> Vec<(String, Reach)> {
    let mut out: Vec<(String, Reach)> = creds
        .connections
        .iter()
        .filter(|c| c.uri.starts_with("http://") || c.uri.starts_with("https://"))
        .map(|c| (trim_slash(&c.uri), Reach::of(c)))
        .collect();
    let typed = std::iter::once(creds.url.as_str()).chain(creds.alt_url.as_deref());
    for url in typed.map(trim_slash).filter(|u| !u.is_empty()) {
        if !out.iter().any(|(base, _)| *base == url) {
            let reach = guess_reach(&url);
            out.push((url, reach));
        }
    }
    // A stable sort keeps plex.tv's own order within each kind.
    out.sort_by_key(|(_, reach)| reach.rank());
    out
}

/// The address a new sign-in starts with before any probe: the first in probe order.
pub(crate) fn first_uri(connections: &[Connection]) -> String {
    let creds = Credentials {
        connections: connections.to_vec(),
        ..Credentials::default()
    };
    candidates(&creds)
        .into_iter()
        .next()
        .map(|(base, _)| base)
        .unwrap_or_default()
}

/// The first address that answers `/identity` as this server, in [`candidates`] order.
/// Every address is tried at once, so a server that lists many unreachable addresses
/// (Docker bridges, old LANs) costs one timeout, not one per address.
/// Blocking: run it on the Plex worker, never the UI thread.
pub fn probe(creds: &Credentials, curl: &str) -> Option<(String, Reach)> {
    let list = candidates(creds);
    let answered: Vec<bool> = std::thread::scope(|scope| {
        let handles: Vec<_> = list
            .iter()
            .map(|(base, reach)| scope.spawn(move || answers(base, *reach, creds, curl)))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(false))
            .collect()
    });
    let (base, reach) = list
        .into_iter()
        .zip(answered)
        .find_map(|(candidate, ok)| ok.then_some(candidate))?;
    // A typed public address that answered reaches the server over the internet.
    let reach = if reach == Reach::Unknown {
        Reach::Remote
    } else {
        reach
    };
    Some((base, reach))
}

fn answers(base: &str, reach: Reach, creds: &Credentials, curl: &str) -> bool {
    let timeout = if reach == Reach::Local {
        LOCAL_TIMEOUT_SECONDS
    } else {
        REMOTE_TIMEOUT_SECONDS
    };
    let headers = [
        format!("X-Plex-Token: {}", creds.token),
        "Accept: application/json".to_owned(),
        format!("X-Plex-Client-Identifier: {}", super::CLIENT_ID),
    ];
    let url = format!("{base}/identity");
    let Ok((http, body)) = curl_exchange::request(
        curl,
        "GET",
        &url,
        &headers,
        None,
        IDENTITY_MAX_BYTES,
        timeout,
    ) else {
        return false;
    };
    if !(200..300).contains(&http) {
        return false;
    }
    creds.machine_id.is_empty() || identity_machine(&body).as_deref() == Some(&creds.machine_id)
}

/// The `machineIdentifier` of an `/identity` reply.
fn identity_machine(raw: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Wrap {
        media_container: Container,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Container {
        #[serde(default)]
        machine_identifier: String,
    }
    serde_json::from_slice::<Wrap>(raw)
        .ok()
        .map(|w| w.media_container.machine_identifier)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};

    fn conn(uri: &str, local: bool, relay: bool) -> Connection {
        Connection {
            uri: uri.into(),
            local,
            relay,
        }
    }

    fn creds() -> Credentials {
        Credentials {
            url: "https://relay.plex.direct:8443".into(),
            token: "srv-token".into(),
            machine_id: "abc".into(),
            connections: vec![
                conn("https://relay.plex.direct:8443", false, true),
                conn("https://1-2-3-4.h.plex.direct:32400", false, false),
                conn("https://10-10-10-4.h.plex.direct:32400", true, false),
            ],
            ..Credentials::default()
        }
    }

    #[test]
    fn candidates_go_local_remote_relay() {
        let list = candidates(&creds());
        let reaches: Vec<Reach> = list.iter().map(|(_, r)| *r).collect();
        assert_eq!(reaches, [Reach::Local, Reach::Remote, Reach::Relay]);
        assert_eq!(list[0].0, "https://10-10-10-4.h.plex.direct:32400");
        assert_eq!(list.len(), 3, "the typed URL is not listed twice");
    }

    #[test]
    fn an_old_file_keeps_its_typed_urls() {
        let old = Credentials {
            url: "http://10.10.10.4:32400/".into(),
            alt_url: Some("https://plex.example.com".into()),
            token: "t".into(),
            ..Credentials::default()
        };
        let list = candidates(&old);
        assert_eq!(list[0], ("http://10.10.10.4:32400".into(), Reach::Local));
        assert_eq!(list[1], ("https://plex.example.com".into(), Reach::Unknown));
    }

    #[test]
    fn probe_takes_the_first_address_that_is_this_server() {
        let dir = sandbox("plex-probe");
        // The local address times out (curl exit 28), the remote one answers as this server.
        let script = r#"cfg=$(cat)
case "$cfg" in
  *10-10-10-4*) exit 28 ;;
  *1-2-3-4*) printf '{"MediaContainer":{"machineIdentifier":"abc"}}\n200' ;;
  *) printf '{}\n200' ;;
esac"#;
        let curl = fake_curl(&dir, script);
        let chosen = probe(&creds(), &curl);
        assert_eq!(
            chosen,
            Some(("https://1-2-3-4.h.plex.direct:32400".into(), Reach::Remote))
        );
    }

    #[test]
    fn probe_skips_another_server_and_falls_to_relay() {
        let dir = sandbox("plex-probe-relay");
        let script = r#"cfg=$(cat)
case "$cfg" in
  *relay*) printf '{"MediaContainer":{"machineIdentifier":"abc"}}\n200' ;;
  *) printf '{"MediaContainer":{"machineIdentifier":"other"}}\n200' ;;
esac"#;
        let curl = fake_curl(&dir, script);
        let chosen = probe(&creds(), &curl);
        assert_eq!(chosen.map(|(_, r)| r), Some(Reach::Relay));
        let none = fake_curl(&sandbox("plex-probe-none"), "cat >/dev/null; exit 7");
        assert_eq!(probe(&creds(), &none), None);
    }
}
