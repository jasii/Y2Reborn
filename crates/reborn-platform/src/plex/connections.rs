//! Which of a Plex server's connections to use: local first, then remote, then relay, each
//! probed with authenticated `GET /` and the server token.

use super::{trim_slash, Credentials};
use crate::curl_exchange;
use serde::{Deserialize, Serialize};

/// Seconds a LAN address has to answer before the next one is tried.
const LOCAL_TIMEOUT_SECONDS: u32 = 2;
/// Seconds a remote or relay address has to answer.
const REMOTE_TIMEOUT_SECONDS: u32 = 6;
/// Largest server root reply read.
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
    candidates_on(creds, crate::wifi::current_ssid().as_deref())
}

/// [`candidates`] for a given Wi-Fi name: the typed local address is probed first on its own
/// Wi-Fi, the typed external ones follow in their order.
fn candidates_on(creds: &Credentials, ssid: Option<&str>) -> Vec<(String, Reach)> {
    let mut out: Vec<(String, Reach)> = creds
        .connections
        .iter()
        .filter(|c| c.uri.starts_with("http://") || c.uri.starts_with("https://"))
        .map(|c| (trim_slash(&c.uri), Reach::of(c)))
        .collect();
    let endpoints = creds.endpoints();
    let local = endpoints.active_local(ssid);
    for url in endpoints.ordered(ssid) {
        if !out.iter().any(|(base, _)| *base == url) {
            let reach = guess_reach(&url);
            out.push((url, reach));
        }
    }
    // A stable sort keeps plex.tv's own order within each kind.
    out.sort_by_key(|(_, reach)| reach.rank());
    // The owner said this one is on the home network: it leads there, whatever its address.
    if let Some(local) = local {
        out.retain(|(base, _)| *base != local);
        out.insert(0, (local, Reach::Local));
    }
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

/// The first address that answers the authenticated root as this server, in [`candidates`] order.
/// Every address is tried at once, so a server that lists many unreachable addresses
/// (Docker bridges, old LANs) costs one timeout, not one per address.
/// Blocking: run it on the Plex worker, never the UI thread.
pub fn probe(creds: &Credentials, curl: &str) -> Option<(String, Reach)> {
    let list = candidates(creds);
    // Start together but only wait for higher-priority addresses. A working
    // local route must not wait for a relay's six-second timeout.
    let creds = std::sync::Arc::new(creds.clone());
    let checks: Vec<_> = list
        .into_iter()
        .map(|(base, reach)| {
            let (tx, rx) = std::sync::mpsc::channel();
            let creds = creds.clone();
            let curl = curl.to_owned();
            let _ = std::thread::Builder::new()
                .name("plex-route".into())
                .spawn(move || {
                    if answers(&base, reach, &creds, &curl) {
                        let _ = tx.send((base, reach));
                    }
                });
            rx
        })
        .collect();
    let (base, reach) = checks.into_iter().find_map(|rx| rx.recv().ok())?;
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
    ]
    .into_iter()
    .chain(creds.endpoints().header_lines())
    .collect::<Vec<_>>();
    let url = format!("{base}/");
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
    identity_machine(&body)
        .is_some_and(|id| !id.is_empty() && (creds.machine_id.is_empty() || id == creds.machine_id))
}

/// The `machineIdentifier` of a server root reply.
pub(super) fn identity_machine(raw: &[u8]) -> Option<String> {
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

    #[test]
    fn the_typed_local_address_leads_on_its_wifi_and_external_ones_follow_in_order() {
        let mut creds = Credentials {
            token: "t".into(),
            ..Credentials::default()
        };
        creds.net.external = vec!["https://one.example".into(), "https://two.example".into()];
        creds.net.local = Some(crate::endpoints::Local {
            ssid: "Home".into(),
            url: "https://nas.example:32400".into(),
        });
        let home = candidates_on(&creds, Some("Home"));
        assert_eq!(home[0], ("https://nas.example:32400".into(), Reach::Local));
        assert_eq!(home[1].0, "https://one.example");
        assert_eq!(home[2].0, "https://two.example");
        let away = candidates_on(&creds, Some("Cafe"));
        assert_eq!(away.len(), 2);
        assert_eq!(away[0].0, "https://one.example");
        creds.net.auto_switch = false;
        assert_eq!(candidates_on(&creds, Some("Home")).len(), 2);
    }

    #[test]
    fn the_probe_sends_the_custom_headers() {
        let dir = sandbox("plex-probe-headers");
        // Probes race in parallel and can outlive the winning route. Validate
        // each request on its own stdin instead of sharing a capture file.
        let script = r#"grep -Fx 'header = "X-Proxy: hdr-secret"' >/dev/null || exit 1
printf '{"MediaContainer":{"machineIdentifier":"abc"}}\n200'"#;
        let curl = fake_curl(&dir, script);
        let mut creds = creds();
        creds.machine_id = String::new();
        creds.net.external = vec!["http://pms.example:32400".into()];
        creds.net.headers = vec![crate::endpoints::Header {
            name: "X-Proxy".into(),
            value: "hdr-secret".into(),
        }];
        assert_eq!(
            probe(&creds, &curl).map(|(_, reach)| reach),
            Some(Reach::Local)
        );
    }
}
