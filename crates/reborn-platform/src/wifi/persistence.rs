use super::{atomic_write, fs, io, Control, Paths};
use std::{os::unix::fs::PermissionsExt, path::PathBuf};

// Same defaults as Y2Linux S02y2-data. A zero-length file passes its existence check.
const DEFAULTS: &[u8] = b"ctrl_interface=/run/wpa_supplicant\nupdate_config=1\ncountry=00\n";
const ERROR: &str = "Wi-Fi settings could not be saved";

fn config(paths: &Paths) -> PathBuf {
    paths.preference.with_file_name("wpa_supplicant.conf")
}

fn read(paths: &Paths) -> io::Result<Vec<u8>> {
    let path = config(paths);
    match fs::metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
        Ok(m) if m.len() > 256 * 1024 => Err(io::Error::other("Wi-Fi config too large")),
        Ok(_) => fs::read(path),
    }
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == b'\n').map(<[u8]>::trim_ascii)
}

/// Run before the first join. Only repair legacy disabled profiles after the
/// interface is ready, never during SELECT_NETWORK's temporary exclusions.
pub(super) fn prepare(paths: &Paths) -> io::Result<bool> {
    let bytes = read(paths)?;
    if bytes.is_empty() {
        atomic_write(&config(paths), DEFAULTS)?;
        return Ok(true);
    }
    let disabled = lines(&bytes).any(|l| l == b"disabled=1");
    Ok(disabled)
}

pub(super) fn recover(paths: &Paths) -> Result<(), String> {
    let c = Control::at(paths)?;
    if c.request("LIST_NETWORKS")?.lines().nth(1).is_some() {
        c.request("ENABLE_NETWORK all")?;
        save(paths, &c)?;
    }
    Ok(())
}

/// Put the last successful owner selection first. Leave earlier choices
/// ranked so the supplicant can fall back without another password prompt.
pub(super) fn prefer(c: &Control, selected: u32) -> Result<(), String> {
    let mut current = None;
    let mut highest = None::<i32>;
    let list = c.request("LIST_NETWORKS")?;
    for row in list.lines().skip(1) {
        let id = row
            .split('\t')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .ok_or(ERROR)?;
        let priority = c
            .request(&format!("GET_NETWORK {id} priority"))?
            .parse::<i32>()
            .map_err(|_| ERROR)?;
        if id == selected {
            current = Some(priority);
        } else {
            highest = Some(highest.unwrap_or(priority).max(priority));
        }
    }
    let current = current.ok_or(ERROR)?;
    if let Some(max) = highest.filter(|p| *p >= current) {
        c.request(&format!(
            "SET_NETWORK {selected} priority {}",
            max.saturating_add(1)
        ))?;
    }
    Ok(())
}

/// Keep the previous file in memory until the new one is complete and durable.
/// Never log the contents or leave a second password file after Forget.
pub(super) fn save(paths: &Paths, c: &Control) -> Result<(), String> {
    let before = read(paths).map_err(|_| ERROR)?;
    let list = c.request("LIST_NETWORKS")?;
    let count = list.lines().skip(1).count();
    // An already running supplicant may have loaded the empty file before
    // prepare(). Reloading it here would discard the live credentials.
    c.request("SET update_config 1")?;
    let result = c.request("SAVE_CONFIG");
    let after = read(paths).map_err(|_| ERROR)?;
    let complete = lines(&after).any(|l| l == b"update_config=1")
        && lines(&after).filter(|l| *l == b"network={").count() == count
        && lines(&after).filter(|l| *l == b"}").count() >= count;
    if !complete || result.as_deref() != Ok("OK") {
        if !complete && before != after && !before.is_empty() {
            atomic_write(&config(paths), &before).map_err(|_| ERROR)?;
        }
        return Err(ERROR.into());
    }
    let path = config(paths);
    let parent = path.parent().ok_or(ERROR)?;
    let file = fs::File::open(&path).map_err(|_| ERROR)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::File::open(parent)?.sync_all())
        .map_err(|_| ERROR.into())
}
