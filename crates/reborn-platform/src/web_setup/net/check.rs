//! Authenticate the unsaved form from the player. Keep tokens and address choices
//! in this request only. Never return upstream error text or credentials.
use super::{is_json, json_error, limit, Request, Shared};
use crate::endpoints::{ImportNet, Net};
use crate::{audiobookshelf, immich, jellyfin, plex, subsonic, subwave};
use serde::Deserialize;
use serde_json::json;
use std::time::Instant;

#[derive(Default, Deserialize)]
#[serde(default)]
struct Draft {
    url: String,
    user: String,
    password: String,
    token: String,
    api_key: String,
    #[serde(flatten)]
    net: ImportNet,
}

const LOGIN: &str = "Sign-in failed. Check your username and password.";
const FAILED: &str = "Could not verify access. Check the address, Wi-Fi and custom headers.";
const OK: &str = "Connection and sign-in succeeded. Nothing was saved.";

pub(super) fn route(name: &str, req: &Request, shared: &Shared, now: Instant) -> (u16, String) {
    if !is_json(req) {
        return json_error(415, "Expected JSON");
    }
    let Ok(draft) = serde_json::from_slice::<Draft>(&req.body) else {
        return json_error(400, "Invalid connection settings");
    };
    if let Some(error) = limit(shared, now) {
        return error;
    }
    match draft.check(name, shared.curl()) {
        Ok(message) => (200, json!({"ok": true, "message": message}).to_string()),
        Err(message) => json_error(400, message),
    }
}

impl Draft {
    fn check(&self, name: &str, curl: &str) -> Result<&'static str, &'static str> {
        let bad_url = "Check the server address, local settings and header names.";
        let ep = self.net.checked(&self.url, None).map_err(|_| bad_url)?;
        ep.validate().map_err(|_| bad_url)?;
        if self.url.trim().is_empty() || ep.external.is_empty() {
            return Err("Enter the server address.");
        }
        let user = self.user.trim();
        let password = &self.password;
        if matches!(name, "navidrome" | "audiobookshelf" | "jellyfin")
            && (user.is_empty() || password.is_empty())
        {
            return Err("Enter your username and password.");
        }
        match name {
            "audiobookshelf" => {
                let client = audiobookshelf::Client::for_setup(ep, curl).map_err(abs_error)?;
                client.login(user, password).map_err(abs_error)?;
                client.libraries().map_err(abs_error)?;
            }
            "navidrome" => {
                subsonic::Client::for_setup(ep, user, password, curl)
                    .and_then(|client| client.ping())
                    .map_err(|error| match error {
                        subsonic::Error::WrongCredentials => LOGIN,
                        _ => FAILED,
                    })?;
            }
            "jellyfin" => {
                let auth = jellyfin::Client::authenticate(Net::new(ep), user, password, curl)
                    .map_err(|error| match error {
                        jellyfin::Error::Http(401 | 403) | jellyfin::Error::SignInRequired => LOGIN,
                        _ => FAILED,
                    })?;
                if auth.access_token.is_empty() || auth.user_id.is_empty() {
                    return Err(LOGIN);
                }
            }
            "immich" if !self.api_key.trim().is_empty() => {
                immich::Client::for_setup(ep, self.api_key.trim(), curl)
                    .albums()
                    .map_err(|_| "Check the Immich address, API key and album access.")?;
            }
            "plex" if !self.token.trim().is_empty() => {
                plex::Client::fetch_machine_id_with(&self.url, self.token.trim(), &ep, curl)
                    .map_err(|_| "Check the Plex server address and token.")?;
            }
            "subwave" => {
                let mut station = subwave::Saved::default();
                station.set_endpoints(ep).map_err(|_| bad_url)?;
                subwave::api::Client::new(&station)
                    .with_curl(curl)
                    .state()
                    .map_err(|_| FAILED)?;
                return Ok("Station responded. This check does not verify the stream password.");
            }
            _ => return Err("Check the service and credentials."),
        }
        Ok(OK)
    }
}

fn abs_error(error: audiobookshelf::Error) -> &'static str {
    use audiobookshelf::Error::*;
    match error {
        WrongCredentials | SignInAgain => LOGIN,
        LocalSignInOff => "This server has disabled password sign-in.",
        ServerTooOld { .. } => "This Audiobookshelf server version is unsupported.",
        NotAuthorized => "Access denied. Check your account and library permissions.",
        RateLimited { .. } => "Too many attempts. Wait before testing again.",
        Tls { .. } => "TLS failed. Check the server certificate and the Y2 clock.",
        Timeout { .. } | Unreachable { .. } => "Server unreachable. Check the address and Wi-Fi.",
        _ => FAILED,
    }
}
