//! Toggleable Wi-Fi Dropbear SSH listener, optional session password, and active-session check.

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

const PID_FILE: &str = "/run/dropbear-wifi.pid";

/// Generate a readable 8-character password from `/dev/urandom`.
pub fn random_password() -> String {
    const CHARS: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut buf = [0u8; 8];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        use std::io::Read as _;
        let _ = f.read_exact(&mut buf);
    }
    buf.iter()
        .map(|b| CHARS[(*b as usize) % CHARS.len()] as char)
        .collect()
}

fn set_root_password(password: Option<&str>) {
    if let Some(pw) = password {
        if let Ok(mut child) = Command::new("/usr/sbin/chpasswd")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = writeln!(stdin, "root:{pw}");
            }
            let _ = child.wait();
        }
    } else {
        let _ = Command::new("/usr/bin/passwd")
            .args(["-l", "root"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Start (or restart) the Wi-Fi Dropbear SSH listener on `<wlan_ip>:22`.
/// When `password` is `Some`, password auth is allowed in addition to `~/.ssh/authorized_keys`.
pub fn start(password: Option<&str>) -> Result<String, String> {
    stop();
    let ip = crate::share::own_address().ok_or("Connect to Wi-Fi first")?;
    let _ = fs::create_dir_all("/etc/dropbear");
    set_root_password(password);

    let bind = format!("{ip}:22");
    let mut args = vec!["-R"];
    if password.is_none() {
        args.extend(["-s", "-g"]);
    }
    args.extend([
        "-j", "-k", "-p", &bind, "-P", PID_FILE, "-K", "10", "-I", "600",
    ]);

    let status = Command::new("/usr/sbin/dropbear")
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to start dropbear: {e}"))?;
    if !status.success() {
        return Err(format!("dropbear exited with {status}"));
    }
    Ok(format!("ssh root@{ip}"))
}

/// Stop the Wi-Fi Dropbear SSH listener (if running) and lock root password login.
pub fn stop() {
    if let Ok(pid_str) = fs::read_to_string(PID_FILE) {
        if let Ok(pid) = pid_str.trim().parse::<u32>() {
            let _ = Command::new("/bin/kill")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_file(PID_FILE);
    }
    set_root_password(None);
}

/// Returns `true` if any TCP connection is currently established on port 22 (`0x0016`).
pub fn ssh_connected() -> bool {
    fs::read_to_string("/proc/net/tcp")
        .map(|s| has_established_ssh(&s))
        .unwrap_or(false)
}

pub fn has_established_ssh(proc_net_tcp: &str) -> bool {
    proc_net_tcp.lines().skip(1).any(|line| {
        let mut cols = line.split_whitespace();
        let _sl = cols.next();
        let local = cols.next();
        let _rem = cols.next();
        let state = cols.next();
        local.is_some_and(|addr| addr.ends_with(":0016")) && state == Some("01")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_established_ssh_in_proc_net_tcp() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1234
   1: BB0A0A0A:0016 020A0A0A:D431 01 00000000:00000000 00:00000000 00000000     0        0 5678
";
        assert!(has_established_ssh(sample));
        let listen_only = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1234
";
        assert!(!has_established_ssh(listen_only));
    }
}
