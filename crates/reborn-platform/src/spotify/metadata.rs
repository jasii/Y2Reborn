//! A private, short-lived connection to the metadata helper. Each pair of
//! request and reply lines is serialized, so responses cannot cross callers.
use super::*;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;

const IDLE: Duration = Duration::from_secs(45);
const LIMIT: Duration = Duration::from_secs(60);
const MAX_REPLY: usize = 4 << 20;

#[derive(Debug, Default)]
pub(super) struct Pool {
    // Only background callers take this gate. Wi-Fi loss, suspend and
    // account changes can interrupt even an outstanding network request.
    serial: Mutex<()>,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    generation: u64,
    worker: Option<Worker>,
}

#[derive(Debug)]
struct Worker {
    child: Child,
    socket: UnixStream,
    used: Instant,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn start(mut program: Process, paths: &Paths) -> io::Result<Self> {
        let (socket, peer) = UnixStream::pair()?;
        let child = program
            .arg("--session")
            .env("REBORN_SPOTIFY_CACHE_DIR", paths.oauth())
            .stdin(OwnedFd::from(peer.try_clone()?))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            socket,
            used: Instant::now(),
        })
    }
}

impl Paths {
    /// Called from the existing player tick, with no new wake timer.
    pub fn maintain_metadata(&self, online: bool) {
        if online {
            self.metadata.expire(Instant::now());
        } else {
            self.metadata.close();
        }
    }
}

impl Pool {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn close(&self) {
        let mut state = self.state();
        state.generation = state.generation.wrapping_add(1);
        state.worker = None;
    }

    fn expire(&self, now: Instant) {
        let Ok(_gate) = self.serial.try_lock() else {
            return;
        };
        let mut state = self.state();
        if state
            .worker
            .as_ref()
            .is_some_and(|w| now.saturating_duration_since(w.used) >= IDLE)
        {
            state.worker = None;
        }
    }

    pub(super) fn browse(
        &self,
        paths: &Paths,
        command: &str,
        arg: &str,
        cursor: &str,
        now: u64,
    ) -> Result<Listing, String> {
        self.query(paths, [command, arg, cursor], now, || {
            Process::new(metadata_path())
        })
    }

    fn query(
        &self,
        paths: &Paths,
        fields: [&str; 3],
        now: u64,
        program: impl Fn() -> Process,
    ) -> Result<Listing, String> {
        let request = serde_json::to_vec(&fields).map_err(|_| Helper::Unreadable.message())?;
        let generation = self.state().generation;
        let deadline = Instant::now() + LIMIT;
        let _gate = self.serial.lock().unwrap_or_else(|e| e.into_inner());
        let ask = || self.request(&program, paths, generation, &request, deadline);
        match ask() {
            Err(Helper::Session) => {
                let mut account = load_account(paths).ok_or(Helper::Session.message())?;
                if self.state().generation != generation {
                    return Err(Helper::Disconnected.message());
                }
                refresh(paths, &mut account, now).map_err(|e| e.message())?;
                ask()
            }
            Err(Helper::Disconnected) => ask(),
            result => result,
        }
        .map_err(|e| e.message())
    }

    fn request(
        &self,
        program: &impl Fn() -> Process,
        paths: &Paths,
        generation: u64,
        request: &[u8],
        deadline: Instant,
    ) -> Result<Listing, Helper> {
        let socket = {
            let mut state = self.state();
            if generation != state.generation {
                return Err(Helper::Disconnected);
            }
            if Instant::now() >= deadline {
                return Err(Helper::Slow);
            }
            if state
                .worker
                .as_ref()
                .is_none_or(|w| w.used.elapsed() >= IDLE)
            {
                state.worker = None;
                state.worker = Some(
                    Worker::start(program(), paths).map_err(|e| Helper::Missing(e.to_string()))?,
                );
            }
            state
                .worker
                .as_ref()
                .ok_or(Helper::Failed)?
                .socket
                .try_clone()
                .map_err(|_| Helper::Failed)?
        };
        let result = exchange(socket, request, deadline);
        let mut state = self.state();
        if generation != state.generation {
            return Err(Helper::Disconnected);
        }
        if matches!(result, Ok(_) | Err(Helper::Failed)) {
            if let Some(worker) = &mut state.worker {
                worker.used = Instant::now();
            }
        } else {
            state.worker = None;
        }
        result
    }
}

fn exchange(mut socket: UnixStream, request: &[u8], deadline: Instant) -> Result<Listing, Helper> {
    fn transport(e: io::Error) -> Helper {
        match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Helper::Slow,
            _ => Helper::Disconnected,
        }
    }
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(Helper::Slow)
    };
    socket.set_write_timeout(Some(left()?)).map_err(transport)?;
    socket
        .write_all(request)
        .and_then(|_| socket.write_all(b"\n"))
        .map_err(transport)?;
    let mut reader = BufReader::new(socket);
    let mut line = Vec::new();
    loop {
        reader
            .get_ref()
            .set_read_timeout(Some(left()?))
            .map_err(transport)?;
        let bytes = reader.fill_buf().map_err(transport)?;
        if bytes.is_empty() {
            return Err(Helper::Disconnected);
        }
        if line.len() + bytes.len() > MAX_REPLY {
            return Err(Helper::Unreadable);
        }
        line.extend_from_slice(bytes);
        let count = bytes.len();
        reader.consume(count);
        if line.ends_with(b"\n") {
            break;
        }
    }
    match line.as_slice() {
        b"auth\n" => Err(Helper::Session),
        b"offline\n" => Err(Helper::Disconnected),
        b"failed\n" => Err(Helper::Failed),
        _ => parse_listing(&line).map_err(|_| Helper::Unreadable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(script: &str) -> Process {
        let mut command = Process::new("sh");
        command.args(["-c", script]);
        command
    }

    fn echo() -> Process {
        helper(
            r#"while IFS= read -r line; do
                printf '{"items":[{"label":"%s"}]}\n' "$(echo "$line" | cut -d '"' -f4)"
            done"#,
        )
    }

    #[test]
    fn overlapping_pages_share_one_child_and_expire_only_while_idle() {
        let paths = Paths::new(Path::new("/unused"));
        let started = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for arg in ["first", "second", "third"] {
                let paths = paths.clone();
                let count = &started;
                s.spawn(move || {
                    let result = paths
                        .metadata
                        .query(&paths, ["search", arg, ""], 0, || {
                            count.fetch_add(1, Ordering::Relaxed);
                            echo()
                        })
                        .unwrap();
                    assert_eq!(result.items[0].label, arg);
                });
            }
        });
        assert_eq!(started.load(Ordering::Relaxed), 1);
        let pool = &paths.metadata;
        let used = pool.state().worker.as_ref().unwrap().used;
        pool.expire(used + IDLE - Duration::from_secs(1));
        assert!(pool.state().worker.is_some());
        pool.expire(used + IDLE);
        assert!(pool.state().worker.is_none());
    }

    #[test]
    fn stale_session_reconnects_once_but_a_listing_error_does_not() {
        let paths = Paths::new(Path::new("/unused"));
        let pool = &paths.metadata;
        let calls = std::cell::Cell::new(0);
        let ask = || {
            pool.query(&paths, ["search", "answer", ""], 0, || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    helper("read -r line; echo offline")
                } else {
                    echo()
                }
            })
        };
        assert_eq!(ask().unwrap().items[0].label, "answer");
        assert_eq!(calls.get(), 2);
        paths.maintain_metadata(false);
        assert!(pool.state().worker.is_none());
        let result = pool.query(&paths, ["playlists", "", ""], 0, || {
            calls.set(calls.get() + 1);
            helper("read -r line; echo failed")
        });
        assert!(result.is_err());
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn closing_a_busy_session_invalidates_waiting_calls() {
        let paths = Paths::new(Path::new("/unused"));
        let pool = &paths.metadata;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let job = s.spawn(|| {
                pool.query(&paths, ["playlists", "", ""], 0, || {
                    tx.send(()).unwrap();
                    helper("read -r line; read -r blocked")
                })
            });
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            pool.close();
            assert!(job.join().unwrap().is_err());
        });
        assert!(rx.try_recv().is_err());
        assert!(pool.state().worker.is_none());
    }

    #[test]
    fn deadline_and_invalid_replies_fail_closed() {
        for (reply, expected) in [
            ("", Helper::Slow),
            ("broken\n", Helper::Unreadable),
            ("auth\n", Helper::Session),
        ] {
            let (a, mut b) = UnixStream::pair().unwrap();
            b.write_all(reply.as_bytes()).unwrap();
            let result = exchange(a, b"[]", Instant::now() + Duration::from_millis(100));
            assert_eq!(result.unwrap_err().message(), expected.message());
        }
    }
}
