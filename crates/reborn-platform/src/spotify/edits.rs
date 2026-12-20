//! User-initiated Spotify Web API writes. Playlist appends must never be replayed
//! after an ambiguous timeout. The playback credentials belong to spotifyd.
use super::*;
use reborn_core::SpotifyEdit;

const API: &str = "https://api.spotify.com/v1";
const INVALID: &str = "Invalid Spotify item";

fn valid(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn request(edit: &SpotifyEdit) -> Result<(&'static str, String), String> {
    match edit {
        SpotifyEdit::Queue(track) if track.strip_prefix("spotify:track:").is_some_and(valid) => {
            Ok((
                "POST",
                format!("{API}/me/player/queue?uri={}", form_encode(track)),
            ))
        }
        SpotifyEdit::Queue(_) => Err(INVALID.into()),
        SpotifyEdit::ToggleShuffle => Ok(("PUT", format!("{API}/me/player/shuffle"))),
        SpotifyEdit::Library { uri, save } => {
            let (kind, id) = uri.rsplit_once(':').ok_or(INVALID)?;
            if !matches!(kind, "spotify:track" | "spotify:album" | "spotify:artist") || !valid(id) {
                return Err(INVALID.into());
            }
            Ok((
                if *save { "PUT" } else { "DELETE" },
                format!("{API}/me/library?uris={}", form_encode(uri)),
            ))
        }
        SpotifyEdit::Add { track, playlist } => {
            if !valid(playlist) || !track.strip_prefix("spotify:track:").is_some_and(valid) {
                return Err(INVALID.into());
            }
            Ok((
                "POST",
                format!(
                    "{API}/playlists/{playlist}/items?uris={}",
                    form_encode(track)
                ),
            ))
        }
    }
}

fn access(paths: &Paths, now: u64) -> Result<String, String> {
    let mut account = load_account(paths).ok_or("Sign in to Spotify first")?;
    if account.access_token.is_empty() || account.expires_at <= now + 30 {
        refresh_token(paths, &mut account, now, false).map_err(|e| e.message())?;
    }
    let token = &account.access_token;
    if token.contains(['\r', '\n']) {
        return Err("Invalid Spotify session".into());
    }
    Ok(account.access_token)
}

fn active_player(body: &[u8]) -> Result<(String, bool), String> {
    #[derive(serde::Deserialize)]
    struct Playback {
        device: Device,
        shuffle_state: bool,
    }
    #[derive(serde::Deserialize)]
    struct Device {
        name: String,
        id: String,
        is_active: bool,
        #[serde(default)]
        is_restricted: bool,
    }
    let state: Playback =
        serde_json::from_slice(body).map_err(|_| "Start Spotify on this player first")?;
    let device = state.device;
    if device.name != "Y2Reborn"
        || !device.is_active
        || device.is_restricted
        || device.id.is_empty()
    {
        return Err("Start Spotify on this player first".into());
    }
    Ok((form_encode(&device.id), state.shuffle_state))
}

pub fn edit(paths: &Paths, edit: &SpotifyEdit, now: u64) -> Result<(), String> {
    let (method, mut url) = request(edit)?;
    let token = access(paths, now)?;
    if matches!(edit, SpotifyEdit::Queue(_) | SpotifyEdit::ToggleShuffle) {
        let (id, shuffle) = active_player(&send(&token, "GET", &format!("{API}/me/player"))?)?;
        if matches!(edit, SpotifyEdit::ToggleShuffle) {
            url.push_str(&format!("?state={}", !shuffle));
        }
        url.push_str(&format!("&device_id={id}"));
    }
    send(&token, method, &url).map(|_| ())
}

pub fn saved(paths: &Paths, uri: &str, now: u64) -> Option<bool> {
    let (_, url) = request(&SpotifyEdit::Library {
        uri: uri.into(),
        save: true,
    })
    .ok()?;
    let body = send(
        &access(paths, now).ok()?,
        "GET",
        &url.replace("/library?", "/library/contains?"),
    )
    .ok()?;
    serde_json::from_slice::<[bool; 1]>(&body)
        .ok()
        .map(|a| a[0])
}
fn send(token: &str, method: &str, url: &str) -> Result<Vec<u8>, String> {
    // Keep the bearer out of argv. Discard error bodies.
    let mut child = Process::new(curl())
        .args([
            "-q",
            "-sS",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--max-time",
            "20",
            "--connect-timeout",
            "10",
            "-A",
            USER_AGENT,
            "-H",
            "@-",
            "-X",
            method,
            "--max-filesize",
            "262144",
            "-w",
            "%{http_code}",
            url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start Spotify request")?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut pipe| writeln!(pipe, "Authorization: Bearer {token}").is_ok());
    let out = child
        .wait_with_output()
        .map_err(|_| "Spotify request interrupted")?;
    if !sent || !out.status.success() {
        return Err("No reply. Check Spotify before retrying.".into());
    }
    let (body, code) = out.stdout.split_at(out.stdout.len().saturating_sub(3));
    if code == b"403" && url.contains("/me/player") {
        return Err("Spotify denied playback control".into());
    }
    response(method, code)?;
    Ok(body.to_vec())
}

fn response(method: &str, code: &[u8]) -> Result<(), String> {
    match code {
        b"200" | b"201" | b"204" => Ok(()),
        b"401" => Err("Sign in to Spotify again".into()),
        b"403" if method == "POST" => Err("Spotify denied playlist editing".into()),
        b"403" => Err("Spotify denied library access".into()),
        b"429" => Err("Spotify is busy. Try again later.".into()),
        _ => Err(format!(
            "Spotify edit failed ({})",
            String::from_utf8_lossy(code)
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playback_edits_require_the_active_player() {
        assert!(active_player(
            br#"{"device":{"name":"Phone","is_active":true,"id":"abc"},"shuffle_state":false}"#
        )
        .is_err());
        let active =
            br#"{"device":{"name":"Y2Reborn","is_active":true,"id":"abc"},"shuffle_state":false}"#;
        assert_eq!(active_player(active).unwrap(), ("abc".into(), false));
    }
    #[test]
    fn reported_status_distinguishes_permission_and_session_errors() {
        assert!(response("POST", b"201").is_ok());
        assert!(response("PUT", b"401").unwrap_err().contains("Sign in"));
        assert!(response("POST", b"403").unwrap_err().contains("playlist"));
        assert!(response("PUT", b"403").unwrap_err().contains("library"));
        assert!(response("POST", b"429").is_err());
    }

    #[test]
    fn writes_use_track_uris_and_reject_foreign_targets() {
        let id = "7a3LWj5xSFhFRYmztS8wgK";
        let track = format!("spotify:track:{id}");
        for (save, method) in [(true, "PUT"), (false, "DELETE")] {
            let edit = SpotifyEdit::Library {
                uri: track.clone(),
                save,
            };
            assert_eq!(
                request(&edit).unwrap(),
                (
                    method,
                    format!("{API}/me/library?uris=spotify%3Atrack%3A{id}")
                )
            );
        }
        let add = |playlist: &str| SpotifyEdit::Add {
            track: track.clone(),
            playlist: playlist.into(),
        };
        assert_eq!(
            request(&add(id)).unwrap(),
            (
                "POST",
                format!("{API}/playlists/{id}/items?uris=spotify%3Atrack%3A{id}")
            )
        );
        assert!(request(&add("../other")).is_err());
        assert!(request(&SpotifyEdit::Add {
            track: format!("spotify:album:{id}"),
            playlist: id.into()
        })
        .is_err());
    }
}
