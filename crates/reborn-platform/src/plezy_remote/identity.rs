//! The account identities Plezy Remote signs in with, from the stored Plex and Jellyfin
//! sign-ins (Plezy's `_createPlexAuthContext` / `_createMediaBrowserAuthContext`).

use super::crypto::{self, Key};
use super::Error;
use crate::{curl_exchange, jellyfin, plex, subsonic};
use serde::Deserialize;
use std::path::Path;

const PLEX_API: &str = "https://clients.plex.tv/api/v2";
const TIMEOUT_SECONDS: u32 = 15;
/// This player's Plezy Remote client id, sent in the `auth` message.
pub const CLIENT_IDENTIFIER: &str = "y2reborn-plezy-remote";

/// One shared identity: secrets stay in memory and are never logged or written.
#[derive(Clone)]
pub struct Identity {
    pub backend: &'static str,
    pub home_secret: Key,
    pub discovery_key: Key,
    pub context_id: String,
    pub user_uuid: String,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("backend", &self.backend)
            .field("context_id", &self.context_id)
            .finish_non_exhaustive()
    }
}

impl Identity {
    pub fn new(backend: &'static str, home_secret: Key, user_uuid: String) -> Result<Self, Error> {
        Ok(Self {
            backend,
            discovery_key: crypto::discovery_key(&home_secret)?,
            context_id: crypto::auth_context_id(&home_secret)?,
            home_secret,
            user_uuid,
        })
    }
}

/// The home id Plezy puts into the secret: always 0, whatever the account's real home id.
const PLEZY_HOME_ID: u64 = 0;

#[derive(Deserialize)]
struct PlexHome {
    #[serde(default)]
    users: Vec<PlexHomeUser>,
}

#[derive(Deserialize)]
struct PlexHomeUser {
    #[serde(default)]
    uuid: String,
    #[serde(default)]
    admin: bool,
}

#[derive(Deserialize)]
struct PlexUser {
    #[serde(default)]
    uuid: String,
}

#[derive(Deserialize)]
struct JellyfinInfo {
    #[serde(default, rename = "Id")]
    id: String,
}

fn get(curl: &str, url: &str, headers: &[String]) -> Result<Vec<u8>, Error> {
    let (http, body) = curl_exchange::request(
        curl,
        "GET",
        url,
        headers,
        None,
        subsonic::JSON_MAX_BYTES,
        TIMEOUT_SECONDS,
    )
    .map_err(|e| Error::Network(subsonic::redact(&e.to_string())))?;
    match http {
        200..=299 => Ok(body),
        401 => Err(Error::SignInRequired),
        other => Err(Error::Network(format!("HTTP {other}"))),
    }
}

/// The Plex Home secret from `clients.plex.tv` (Plezy's home id 0 + admin UUID), looked up with
/// the account (admin) token; the user UUID is the active Home user's, else the signed-in
/// account's, falling back to the admin's as Plezy does.
fn plex_identity(creds: &plex::Credentials, curl: &str) -> Result<Identity, Error> {
    let headers = vec![
        format!("X-Plex-Token: {}", creds.account_token()),
        "Accept: application/json".to_owned(),
        format!("X-Plex-Client-Identifier: {CLIENT_IDENTIFIER}"),
        "X-Plex-Product: Y2Reborn".to_owned(),
    ];
    let raw = get(curl, &format!("{PLEX_API}/home/users"), &headers)?;
    let home: PlexHome =
        serde_json::from_slice(&raw).map_err(|e| Error::Protocol(e.to_string()))?;
    let admin = home
        .users
        .iter()
        .find(|u| u.admin && !u.uuid.is_empty())
        .ok_or(Error::NoPlexHome)?;
    // Plezy builds its home from cached users with id 0 (`materializePlexHome`), so the
    // real home id must not go into the secret or no beacon verifies.
    let secret = crypto::plex_home_secret(PLEZY_HOME_ID, &admin.uuid)?;
    if !creds.user_uuid.is_empty() {
        return Identity::new("plex", secret, creds.user_uuid.clone());
    }
    let me = get(curl, &format!("{PLEX_API}/user"), &headers)
        .ok()
        .and_then(|raw| serde_json::from_slice::<PlexUser>(&raw).ok())
        .map(|u| u.uuid)
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| admin.uuid.clone());
    Identity::new("plex", secret, me)
}

/// The Jellyfin secret from the server id (`/System/Info/Public`) and the signed-in user id.
fn jellyfin_identity(creds: &jellyfin::Credentials, curl: &str) -> Result<Identity, Error> {
    let mut last = Error::Network("no Jellyfin URL".into());
    let endpoints = creds.endpoints();
    let headers = ["Accept: application/json".to_owned()]
        .into_iter()
        .chain(endpoints.header_lines())
        .collect::<Vec<_>>();
    for base in endpoints.ordered(crate::wifi::current_ssid().as_deref()) {
        let url = format!("{base}/System/Info/Public");
        let info = match get(curl, &url, &headers) {
            Ok(raw) => serde_json::from_slice::<JellyfinInfo>(&raw)
                .map_err(|e| Error::Protocol(e.to_string()))?,
            Err(e) => {
                last = e;
                continue;
            }
        };
        if info.id.is_empty() || creds.user_id.is_empty() {
            return Err(Error::Protocol("Jellyfin server id missing".into()));
        }
        let secret = crypto::jellyfin_secret(&info.id, &creds.user_id)?;
        return Identity::new("jellyfin", secret, creds.user_id.clone());
    }
    Err(last)
}

/// Every identity the stored sign-ins give (Plex first). Errs only when none could be made,
/// with the Plex reason when Plex was signed in.
pub fn load_identities(root: &Path, curl: &str) -> Result<Vec<Identity>, Error> {
    let mut out = Vec::new();
    let mut first_error = None;
    if let Some(creds) = plex::load_credentials(root) {
        match plex_identity(&creds, curl) {
            Ok(id) => out.push(id),
            Err(e) => first_error = Some(e),
        }
    }
    if let Some(creds) = jellyfin::load_credentials(root) {
        match jellyfin_identity(&creds, curl) {
            Ok(id) => out.push(id),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if out.is_empty() {
        return Err(first_error.unwrap_or(Error::SignInRequired));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};

    #[test]
    fn no_sign_in_is_reported() {
        let dir = sandbox("plezy-identity-none");
        assert_eq!(
            load_identities(&dir, "curl").map(|v| v.len()),
            Err(Error::SignInRequired)
        );
    }

    #[test]
    fn plex_home_reply_makes_the_home_identity() {
        let dir = sandbox("plezy-identity-plex");
        let creds = plex::Credentials {
            url: "http://plex.local:32400".into(),
            alt_url: None,
            token: "tok".into(),
            machine_id: String::new(),
            ..plex::Credentials::default()
        };
        let script = concat!(
            r#"cat >/dev/null; printf '{"id":12345,"users":[{"uuid":"u2","admin":false},"#,
            r#"{"uuid":"ABCdef-0123","admin":true}]}\n200'"#
        );
        let curl = fake_curl(&dir, script);
        let id = plex_identity(&creds, &curl).expect("identity");
        assert_eq!(
            crypto::hex(&id.home_secret),
            "1b2f617c923c1a7c46d548092273d5a255303e9508ce2d34b4ea5d0ad4f729b1"
        );
        // The fake answers /user with the home reply too, which has no uuid: admin fallback.
        assert_eq!(id.user_uuid, "ABCdef-0123");
        assert_eq!(id.context_id, "v1.4ch46NG1xkuFfUt_KP6v8A");
    }

    #[test]
    fn a_switched_user_keeps_the_admin_home_and_sends_its_own_uuid() {
        let dir = sandbox("plezy-identity-switched");
        let log = dir.join("cfg");
        let creds = plex::Credentials {
            url: "http://plex.local:32400".into(),
            token: "kid-server".into(),
            account_token: "admin-acct".into(),
            user_uuid: "kid-uuid".into(),
            ..plex::Credentials::default()
        };
        let script = format!(
            concat!(
                r#"cat > '{}'; printf '{{"id":1,"users":[{{"uuid":"ABCdef-0123","#,
                r#""admin":true}}]}}\n200'"#
            ),
            log.display()
        );
        let curl = fake_curl(&dir, &script);
        let id = plex_identity(&creds, &curl).expect("identity");
        assert_eq!(id.user_uuid, "kid-uuid");
        assert_eq!(id.context_id, "v1.4ch46NG1xkuFfUt_KP6v8A");
        let sent = std::fs::read_to_string(&log).expect("cfg");
        assert!(
            sent.contains("admin-acct"),
            "home looked up with the account token"
        );
        assert!(!sent.contains("kid-server"));
    }
}
