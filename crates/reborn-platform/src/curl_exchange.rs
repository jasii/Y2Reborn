//! One bounded curl request for the Plex, Jellyfin and Immich clients, and the 0600 write
//! their token files share.

use crate::subsonic::{self, Error};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Stdio;

/// Room after the body for `--write-out "\n%{http_code}"`.
const TRAILER_MAX: usize = 16;

/// Run `curl` for `method url` and return the HTTP status and body.
///
/// Headers and body go to curl as config lines on stdin, so a credential never shows on the
/// command line. A reply over `max_body` bytes stops curl (killed and reaped) and gives
/// [`Error::TooLarge`] instead of leaving curl blocked on a full pipe.
pub(crate) fn check(
    curl: &str,
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<&str>,
    max_body: usize,
    timeout_seconds: u32,
) -> Result<(u16, Vec<u8>), Error> {
    crate::connection_retry::run(
        || request(curl, method, url, headers, body, max_body, timeout_seconds),
        crate::connection_retry::http,
    )
}

/// Send once. Callers that can safely repeat a service check use `check`.
pub(crate) fn request(
    curl: &str,
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<&str>,
    max_body: usize,
    timeout_seconds: u32,
) -> Result<(u16, Vec<u8>), Error> {
    let cmd = subsonic::curl_command_no_redirects(curl);
    exchange(cmd, method, url, headers, body, max_body, timeout_seconds)
}

/// A plain GET with no credential that follows redirects (at most 5, http(s) only): for a
/// public picture whose address answers with a redirect, such as a plex.tv avatar.
pub(crate) fn get_following(
    curl: &str,
    url: &str,
    max_body: usize,
    timeout_seconds: u32,
) -> Result<(u16, Vec<u8>), Error> {
    let cmd = subsonic::curl_command(curl);
    exchange(cmd, "GET", url, &[], None, max_body, timeout_seconds)
}

fn exchange(
    mut cmd: std::process::Command,
    method: &str,
    url: &str,
    headers: &[String],
    body: Option<&str>,
    max_body: usize,
    timeout_seconds: u32,
) -> Result<(u16, Vec<u8>), Error> {
    let mut config = subsonic::config_line("url", url);
    for header in headers {
        config.push_str(&subsonic::config_line("header", header));
    }
    if let Some(json) = body {
        config.push_str(&subsonic::config_line(
            "header",
            "Content-Type: application/json",
        ));
        config.push_str(&subsonic::config_line("data-raw", json));
    }
    cmd.args(["-X", method])
        .args(["--max-time", &timeout_seconds.to_string()])
        .args(["--write-out", "\n%{http_code}"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        subsonic::spawn_with_config(&mut cmd, &config).map_err(|e| Error::Tool(e.to_string()))?;
    let cap = max_body + TRAILER_MAX;
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        // One byte past the cap tells "exactly full" from "more to come".
        let read = stdout.take(cap as u64 + 1).read_to_end(&mut out);
        if let Err(e) = read {
            let _ = child.kill();
            let _ = child.wait();
            return Err(subsonic::io_error(e));
        }
    }
    if out.len() > cap {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::TooLarge);
    }
    let stderr = subsonic::read_stderr(&mut child);
    let status = child.wait().map_err(subsonic::io_error)?;
    if !status.success() {
        return Err(subsonic::curl_error(status.code(), &stderr));
    }
    let split = out.iter().rposition(|b| *b == b'\n');
    let (raw_body, code) = split.map_or((&out[..], &[][..]), |at| (&out[..at], &out[at + 1..]));
    if raw_body.len() > max_body {
        return Err(Error::TooLarge);
    }
    let http = String::from_utf8_lossy(code)
        .trim()
        .parse::<u16>()
        .unwrap_or(0);
    Ok((http, raw_body.to_vec()))
}

/// Write `data` to `path` through a temp file created with mode 0600, then rename it into
/// place. Every failure is reported; a stale temp file is removed first so its old mode and
/// owner never carry over.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = options.open(&tmp).and_then(|mut file| {
        file.write_all(data)?;
        file.sync_all()
    });
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    pub(crate) fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("curlx-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    // A concurrent fork can inherit the writer until exec, even after we close
    // it. Retry only the harmless probe, never the simulated request.
    pub(super) fn probe(
        mut run: impl FnMut() -> std::io::Result<std::process::ExitStatus>,
    ) -> std::io::Result<std::process::ExitStatus> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match run() {
                Err(e)
                    if e.raw_os_error() == Some(libc::ETXTBSY)
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    /// Publish a mock curl only after Linux can execute it.
    pub(crate) fn fake_curl(dir: &Path, script: &str) -> String {
        let path = dir.join("curl");
        let temp = dir.join(".curl.tmp");
        let mut file = fs::File::create(&temp).expect("script");
        file.write_all(format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{script}\n").as_bytes())
            .expect("script");
        file.sync_all().expect("sync");
        drop(file);
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o755)).expect("chmod");
        let status = probe(|| std::process::Command::new(&temp).arg("--probe").status())
            .expect("execute mock curl probe");
        assert!(status.success(), "mock curl probe failed: {status}");
        fs::rename(&temp, &path).expect("rename");
        path.to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curl_exchange::test_support::{fake_curl, sandbox};
    use std::os::unix::fs::PermissionsExt;

    #[cfg(target_os = "linux")]
    #[test]
    fn busy_mock_retries_without_consuming_a_request() {
        let dir = sandbox("busy-probe");
        let curl = fake_curl(&dir, r#"echo called >> "$0.log""#);
        let mut writer = Some(fs::OpenOptions::new().write(true).open(&curl).unwrap());
        let mut attempts = 0;
        let status = test_support::probe(|| {
            attempts += 1;
            let result = std::process::Command::new(&curl).arg("--probe").status();
            drop(writer.take());
            result
        })
        .unwrap();
        assert!(status.success());
        assert!(attempts >= 2);
        assert!(!dir.join("curl.log").exists());
        assert!(std::process::Command::new(curl).status().unwrap().success());
        assert_eq!(
            fs::read_to_string(dir.join("curl.log")).unwrap(),
            "called\n"
        );
    }

    #[test]
    fn returns_status_and_body() {
        let dir = sandbox("ok");
        let curl = fake_curl(&dir, "cat >/dev/null; printf 'hello\\n200'");
        let got = request(&curl, "GET", "http://h/x", &[], None, 100, 5).expect("reply");
        assert_eq!(got, (200, b"hello".to_vec()));
    }

    #[test]
    fn endless_reply_is_cut_off_and_curl_reaped() {
        let dir = sandbox("big");
        let curl = fake_curl(&dir, "cat >/dev/null; yes aaaaaaaaaaaaaaaa");
        let got = request(&curl, "GET", "http://h/x", &[], None, 1000, 5);
        assert_eq!(got, Err(Error::TooLarge));
    }

    #[test]
    fn body_and_secrets_go_through_stdin_not_argv() {
        let dir = sandbox("stdin");
        let seen = dir.join("seen");
        let script = format!(
            "printf '%s\\n' \"$@\" > '{0}.args'\ncat > '{0}.stdin'\nprintf '\\n204'",
            seen.display()
        );
        let curl = fake_curl(&dir, &script);
        let headers = ["X-Test: abc".to_owned()];
        let got = request(
            &curl,
            "POST",
            "http://h/x",
            &headers,
            Some("{\"Pw\":\"s3cret\"}"),
            100,
            5,
        )
        .expect("reply");
        assert_eq!(got.0, 204);
        let args = fs::read_to_string(dir.join("seen.args")).expect("args");
        assert!(!args.contains("s3cret"), "{args}");
        let stdin = fs::read_to_string(dir.join("seen.stdin")).expect("stdin");
        assert!(stdin.contains("data-raw"), "{stdin}");
        assert!(stdin.contains("s3cret"), "{stdin}");
    }

    #[test]
    fn private_write_is_0600_even_over_a_stale_tmp() {
        let dir = sandbox("priv");
        let path = dir.join("tok.json");
        fs::write(path.with_extension("tmp"), "old").expect("stale");
        fs::set_permissions(
            path.with_extension("tmp"),
            fs::Permissions::from_mode(0o666),
        )
        .expect("chmod");
        write_private(&path, b"{}").expect("write");
        let mode = fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read(&path).expect("read"), b"{}");
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn private_write_reports_rename_failure() {
        let dir = sandbox("rename");
        let path = dir.join("target");
        fs::create_dir_all(&path).expect("dir in the way");
        fs::write(path.join("f"), "x").expect("fill");
        assert!(write_private(&path, b"{}").is_err());
    }
}
