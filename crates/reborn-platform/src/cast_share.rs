//! One expiring, anonymous Navidrome track. Never expose an account URL.
use super::{curl_command_no_redirects, parse_reply, spawn_with_config, url_config, Client};
use serde::Deserialize;
use std::{
    io::Read,
    process::Stdio,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) struct Share {
    owner: Client,
    base: String,
    id: String,
    pub url: String,
}

fn fetch(client: &Client, url: &str) -> Option<Vec<u8>> {
    let mut cmd = curl_command_no_redirects(&client.curl);
    cmd.args([
        "--fail",
        "--max-time",
        "4",
        "--max-filesize",
        "65536",
        "--write-out",
        "%{http_code}",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let mut child = spawn_with_config(&mut cmd, &url_config(url, &[])).ok()?;
    let mut data = Vec::new();
    let read = child.stdout.take()?.take(65540).read_to_end(&mut data);
    if !child.wait().ok()?.success()
        || read.is_err()
        || data.len() > 65539
        || !data.ends_with(b"200")
    {
        return None;
    }
    data.truncate(data.len() - 3);
    Some(data)
}

fn safe(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn signed_url(base: &str, body: &str) -> Option<String> {
    let mut urls = body
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'));
    let url = urls.next()?;
    let token = url.strip_prefix(&format!("{base}/share/s/"))?;
    let mut parts = token.split('.');
    (urls.next().is_none()
        && (0..3).all(|_| parts.next().is_some_and(safe))
        && parts.next().is_none())
    .then(|| url.to_owned())
}

#[derive(Deserialize)]
struct Created {
    shares: Shares,
}

#[derive(Deserialize)]
struct Shares {
    share: Vec<SharedTrack>,
}

#[derive(Deserialize)]
struct SharedTrack {
    id: String,
    expires: Option<String>,
    #[serde(default)]
    entry: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
}

impl SharedTrack {
    fn valid(&self, track: &str, expiry: u64) -> bool {
        self.expires
            .as_deref()
            .and_then(crate::subwave::rfc3339_ms)
            .is_some_and(|e| e.abs_diff(expiry) <= 1000)
            && matches!(self.entry.as_slice(), [entry] if entry.id == track)
    }
}

impl Share {
    pub fn create(client: &Client, track: &str) -> Option<Self> {
        let base = client.net().first();
        if !client.net().headers().is_empty()
            || !base.starts_with("https://")
            || base.contains(['@', '?', '#', '\\'])
            || !safe(track)
        {
            return None;
        }
        let ping = fetch(client, &client.url_at(&base, "ping", &[]))?;
        let server = parse_reply::<super::PingBody>(&ping).ok()?;
        if !server.product.eq_ignore_ascii_case("navidrome") {
            return None;
        }
        let expiry = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64
            + 3600000;
        let url = client.url_at(
            &base,
            "createShare",
            &[
                ("id", track.to_owned()),
                ("expires", expiry.to_string()),
                ("downloadable", "false".into()),
            ],
        );
        let json = parse_reply::<Created>(&fetch(client, &url)?).ok()?;
        let [item] = json.shares.share.as_slice() else {
            return None;
        };
        if !safe(&item.id) {
            return None;
        }
        let id = item.id.clone();
        let mut share = Self {
            owner: client.clone(),
            base,
            id,
            url: String::new(),
        };
        if !item.valid(track, expiry) {
            return None;
        }
        let playlist = fetch(client, &format!("{}/share/{}/m3u", share.base, share.id))?;
        share.url = signed_url(&share.base, std::str::from_utf8(&playlist).ok()?)?;
        Some(share)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        let client = self.owner.clone();
        let url = client.url_at(&self.base, "deleteShare", &[("id", self.id.clone())]);
        let _ = std::thread::Builder::new()
            .name("cast-revoke".into())
            .spawn(move || {
                let _ = fetch(&client, &url);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_signed_track_on_original_base_only() {
        let base = "https://music.test/nav";
        let url = "https://music.test/nav/share/s/a.b.c";
        assert_eq!(
            signed_url(base, &format!("#EXTM3U\n{url}\n")).as_deref(),
            Some(url)
        );
        for bad in [
            format!("{url}?t=secret"),
            format!("{url}\n{url}"),
            url.replace(".test", ".evil"),
            url.replace("/nav", ""),
            url.replace("a.b.c", "../x"),
        ] {
            assert!(signed_url(base, &bad).is_none());
        }
    }
    #[test]
    fn verify_expiry_and_exact_song() {
        let item = SharedTrack {
            id: "temporary".into(),
            expires: Some("2024-01-01T00:00:00Z".into()),
            entry: vec![Entry { id: "song".into() }],
        };
        assert!(item.valid("song", 1704067200000));
        assert!(!item.valid("song", 1704060000000));
        assert!(!item.valid("other", 1704067200000));
    }
}
