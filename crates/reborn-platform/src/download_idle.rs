//! Release the sleep blocker only from the worker, between attempts.
//! A download in progress must finish or report WaitingForWifi first.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Condvar, Mutex,
};

#[derive(Default)]
pub(crate) struct DownloadIdle {
    defer: Mutex<bool>,
    wake: Condvar,
}

impl DownloadIdle {
    pub fn set(&self, defer: bool) {
        let mut idle = self.defer.lock().unwrap_or_else(|e| e.into_inner());
        if *idle != defer {
            *idle = defer;
            if !defer {
                self.wake.notify_one();
            }
        }
    }

    pub fn waiting(&self, active: &AtomicBool) {
        let mut idle = self.defer.lock().unwrap_or_else(|e| e.into_inner());
        if !*idle {
            return;
        }
        let was_active = active.swap(false, Ordering::SeqCst);
        while *idle {
            idle = self.wake.wait(idle).unwrap_or_else(|e| e.into_inner());
        }
        active.store(was_active, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_waiting_releases_a_job_and_resume_restores_it() {
        let idle = DownloadIdle::default();
        let active = AtomicBool::new(true);
        idle.set(true);
        assert!(active.load(Ordering::SeqCst));
        std::thread::scope(|scope| {
            scope.spawn(|| idle.waiting(&active));
            let started = std::time::Instant::now();
            while active.load(Ordering::SeqCst) && started.elapsed().as_secs() < 3 {
                std::thread::yield_now();
            }
            let parked = !active.load(Ordering::SeqCst);
            idle.set(false);
            assert!(parked);
        });
        assert!(active.load(Ordering::SeqCst));
    }
}
