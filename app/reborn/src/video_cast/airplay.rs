//! The worker owns one connection. Dropping a presentation also drops its
//! pending upgrade, timing state or receiver-restricted photo host.
use super::{
    slides, two, AirPlayJob, AirPlayMode, AirPlayReply, AirPlayVideo, Duration, Ipv4Addr, Monitor,
    Pairing, PendingMedia, Receiver, Sender, Timeline, TransportCommand, VideoPin,
};
use slides::Display;
use std::sync::mpsc::RecvTimeoutError;

struct Movie {
    credentials: Option<Pairing>,
    monitor: Monitor,
    timeline: Timeline,
    upgrade: Option<(String, u64)>,
}

enum Presentation {
    Movie(Box<Movie>),
    Photo(Display),
}

struct Session {
    epoch: u64,
    client: AirPlayVideo,
    showing: Presentation,
}

impl Session {
    fn safe_to_stop(&self) -> bool {
        match &self.showing {
            Presentation::Movie(m) => m.monitor.missed == 0 && !m.monitor.suspect,
            _ => true,
        }
    }

    fn wake_after(&self) -> Option<Duration> {
        match &self.showing {
            Presentation::Photo(Display::Still(slide)) => Some(slide.poll_interval()),
            Presentation::Photo(Display::Mirror(_)) => Some(Duration::from_secs(1)),
            Presentation::Movie(_) if self.client.uses_queue() => Some(Duration::from_secs(8)),
            _ => None,
        }
    }
}

struct Worker {
    active: Option<Session>,
    replies: Sender<AirPlayReply>,
}

struct Target {
    mode: AirPlayMode,
    address: Ipv4Addr,
    port: u16,
    pairing: Option<Pairing>,
}

impl Target {
    fn matches(&self, client: &AirPlayVideo) -> bool {
        client.is_for(self.mode, self.address, self.port)
    }
}

pub(super) fn airplay_worker(jobs: Receiver<AirPlayJob>, replies: Sender<AirPlayReply>) {
    let mut worker = Worker {
        active: None,
        replies,
    };
    loop {
        let job = match worker.active.as_ref().and_then(Session::wake_after) {
            Some(wait) => match jobs.recv_timeout(wait) {
                Ok(job) => job,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    worker.idle();
                    continue;
                }
            },
            None => match jobs.recv() {
                Ok(job) => job,
                Err(_) => break,
            },
        };
        match job {
            AirPlayJob::Play {
                epoch,
                mode,
                address,
                port,
                pairing,
                hints,
                url,
                start_ms,
                duration_ms,
            } => {
                worker.load(
                    epoch,
                    Target {
                        mode,
                        address,
                        port,
                        pairing,
                    },
                    PendingMedia::Video {
                        hints,
                        url,
                        start_ms,
                        duration_ms,
                    },
                );
            }
            AirPlayJob::Photo {
                epoch,
                mode,
                address,
                port,
                pairing,
                hints,
                jpeg,
            } => {
                worker.load(
                    epoch,
                    Target {
                        mode,
                        address,
                        port,
                        pairing,
                    },
                    PendingMedia::Photo(jpeg, hints),
                );
            }
            AirPlayJob::Preload(epoch, jpeg) => {
                if let Some(Session {
                    client,
                    showing: Presentation::Photo(Display::Jpeg(_, flags)),
                    ..
                }) = worker.active.as_mut().filter(|s| s.epoch == epoch)
                {
                    client.preload_photo(&jpeg, *flags);
                }
            }
            AirPlayJob::Command(epoch, cmd) => worker.control(epoch, cmd),
            AirPlayJob::Poll(epoch) => worker.poll(epoch),
            AirPlayJob::WaitForAudio(done) => {
                let _ = done.recv_timeout(Duration::from_secs(6));
            }
            AirPlayJob::Stop(done) => {
                worker.stop();
                if let Some(done) = done {
                    let _ = done.send(());
                }
            }
        }
    }
}

impl Worker {
    fn stop(&mut self) {
        if let Some(mut session) = self.active.take() {
            if session.safe_to_stop() {
                let _ = session.client.stop();
            }
            let _ = self.replies.send(AirPlayReply::Stopped {
                epoch: session.epoch,
            });
        }
    }

    fn fail(&mut self, epoch: u64, why: String) {
        self.active = None;
        let _ = self.replies.send(AirPlayReply::Failed {
            epoch,
            why,
            fatal: true,
        });
    }

    fn idle(&mut self) {
        let Some(Session {
            epoch,
            client,
            showing,
        }) = &mut self.active
        else {
            return;
        };
        let id = *epoch;
        match showing {
            Presentation::Photo(Display::Still(slide)) => {
                if let Err(why) = slide.tick(id, client, &self.replies) {
                    self.fail(id, why);
                }
            }
            Presentation::Movie(_) => {
                // Normal status polls already send feedback. Only send a
                // separate heartbeat if the UI has been delayed.
                if client.keep_alive().is_err() {
                    let _ = self.replies.send(AirPlayReply::PollMissed { epoch: id });
                }
            }
            Presentation::Photo(Display::Jpeg(..)) => {}
            Presentation::Photo(Display::Mirror(m)) => match m.tick(client) {
                Ok(Some(next)) => *showing = Presentation::Photo(next),
                Ok(None) => {}
                Err(why) => self.fail(id, why),
            },
        }
    }

    fn load(&mut self, epoch: u64, target: Target, media: PendingMedia) {
        let mut previous = None;
        let mut replaced = None;
        let mut slide = None;
        if let Some(mut old) = self.active.take().filter(Session::safe_to_stop) {
            let same = target.matches(&old.client);
            match (old.showing, &media) {
                (Presentation::Movie(m), PendingMedia::Video { .. }) if same => {
                    // Never send a delayed /stop to the replacement movie.
                    if target.pairing == m.credentials && old.client.ready_for_replacement() {
                        replaced = Some(m.monitor.duration);
                        previous = Some(old.client);
                    }
                }
                (Presentation::Photo(display), PendingMedia::Photo(_, hints))
                    if same && hints.photo_mode == display.mode() =>
                {
                    match display {
                        Display::Still(_) => {
                            slide = Some(display);
                            let _ = old.client.stop();
                        }
                        Display::Mirror(ref m) if m.pairing != target.pairing => {
                            let _ = old.client.stop();
                        }
                        _ => {
                            slide = Some(display);
                            previous = Some(old.client);
                        }
                    }
                }
                _ => {
                    let _ = old.client.stop();
                }
            }
        }
        let mut client = match previous {
            Some(client) => client,
            None => match AirPlayVideo::try_connect(
                target.mode,
                target.address,
                target.port,
                target.pairing.as_ref(),
            ) {
                Ok(client) => client,
                Err(two::Error::PinNeeded | two::Error::Unpaired) => {
                    let _ = self.replies.send(AirPlayReply::NeedsPin(VideoPin {
                        epoch,
                        address: target.address,
                        port: target.port,
                        media,
                    }));
                    return;
                }
                Err(e) => {
                    self.fail(epoch, e.text());
                    return;
                }
            },
        };
        let showing = match media {
            PendingMedia::Video {
                hints,
                url,
                start_ms,
                duration_ms,
            } => {
                if let Err(why) = client.play_movie(&url, start_ms, duration_ms, &hints) {
                    self.fail(epoch, why);
                    return;
                }
                let mut upgrade = None;
                if target.mode == AirPlayMode::AirPlay2 {
                    let queue = client.uses_queue();
                    let _ = self.replies.send(AirPlayReply::Route(epoch, queue));
                    if !queue && (hints.apple_tv || client.is_apple_tv()) && replaced.is_none() {
                        upgrade = Some((url, start_ms));
                    }
                }
                Presentation::Movie(Box::new(Movie {
                    credentials: target.pairing,
                    monitor: Monitor::new(duration_ms, replaced),
                    timeline: Timeline::new(start_ms),
                    upgrade,
                }))
            }
            PendingMedia::Photo(jpeg, hints) => {
                let result = slides::display(
                    &mut client,
                    target.address,
                    jpeg,
                    &hints,
                    slide,
                    target.pairing.as_ref(),
                );
                // A size or format rejection is specific to this file, not the endpoint.
                if hints.native_confirmed
                    && matches!(client.photo_status(), Some((_, 404 | 405 | 501)))
                {
                    let _ = self.replies.send(AirPlayReply::PhotoUnavailable(epoch));
                }
                match result {
                    Ok(display) => {
                        match &display {
                            Display::Jpeg(..) => {
                                let _ = self.replies.send(AirPlayReply::PhotoShown(epoch));
                            }
                            Display::Mirror(m) => {
                                let _ = self.replies.send(AirPlayReply::PhotoFallback(
                                    epoch,
                                    "Mirror",
                                    m.detail.clone(),
                                ));
                            }
                            Display::Still(_) => {}
                        }
                        Presentation::Photo(display)
                    }
                    Err(why) => {
                        self.fail(epoch, why);
                        return;
                    }
                }
            }
        };
        self.active = Some(Session {
            epoch,
            client,
            showing,
        });
    }

    fn control(&mut self, id: u64, cmd: TransportCommand) {
        if self.active.as_ref().is_none_or(|s| s.epoch != id) {
            return;
        }
        if matches!(cmd, TransportCommand::Stop) {
            self.stop();
            return;
        }
        let Some(Session {
            epoch,
            client,
            showing: Presentation::Movie(movie),
        }) = &mut self.active
        else {
            return;
        };
        let Movie {
            monitor,
            timeline,
            upgrade,
            ..
        } = movie.as_mut();
        *upgrade = None;
        if monitor.suspect {
            return;
        }
        if timeline.request(&cmd, monitor.duration) {
            if monitor.missed == 0 && !timeline.in_flight() && timeline.send(client).is_err() {
                monitor.missed = 1;
                let _ = self
                    .replies
                    .send(AirPlayReply::PollMissed { epoch: *epoch });
            }
            return;
        }
        if monitor.missed > 0 {
            let _ = self.replies.send(AirPlayReply::Failed {
                epoch: *epoch,
                why: "AirPlay reconnecting. Try again shortly.".into(),
                fatal: false,
            });
            return;
        }
        let res = match cmd {
            TransportCommand::PlayPause => timeline.set_paused(client, !timeline.paused),
            TransportCommand::Play => timeline.set_paused(client, false),
            TransportCommand::Pause => timeline.set_paused(client, true),
            TransportCommand::Stop
            | TransportCommand::SeekTicks(_)
            | TransportCommand::SkipSeconds(_)
            | TransportCommand::SetVolume(_)
            | TransportCommand::Next
            | TransportCommand::Previous => Ok(()),
        };
        if let Err(why) = res {
            monitor.missed = 1;
            let _ = self.replies.send(AirPlayReply::Failed {
                epoch: *epoch,
                why,
                fatal: false,
            });
        }
    }

    fn poll(&mut self, epoch: u64) {
        let Some(Session {
            epoch: current,
            client,
            showing: Presentation::Movie(movie),
        }) = &mut self.active
        else {
            return;
        };
        let Movie {
            monitor,
            timeline,
            credentials,
            upgrade,
        } = movie.as_mut();
        if *current != epoch {
            return;
        }
        // Only upgrade an unconfirmed Apple TV load on its original
        // connection. Never replay a seek, a pause or an active movie.
        let info = if upgrade.is_some() {
            let info = client.probe_movie();
            if monitor.idle_start(&info) {
                if let Some((url, start)) = upgrade.take() {
                    let reply = match client.upgrade_movie(&url, start, monitor.duration) {
                        Ok(()) => {
                            *monitor = Monitor::new(monitor.duration, None);
                            let _ = self.replies.send(AirPlayReply::Route(epoch, true));
                            AirPlayReply::Preparing(epoch)
                        }
                        Err(why) => {
                            self.active = None;
                            AirPlayReply::Disconnected(epoch, why)
                        }
                    };
                    let _ = self.replies.send(reply);
                    return;
                }
            } else if !matches!(&info, Ok(Some(s)) if s.empty) {
                *upgrade = None;
            }
            info.and_then(|s| s.ok_or_else(|| "AirPlay movie status refused".into()))
        } else if monitor.missed == 0 || monitor.loading > 0 {
            client.playback_info()
        } else {
            client.refresh_playback_info(credentials.as_ref())
        };
        let reply = monitor.observe(epoch, client, timeline, info);
        match &reply {
            AirPlayReply::Stopped { .. }
            | AirPlayReply::Ended(_)
            | AirPlayReply::Disconnected(..)
            | AirPlayReply::Failed { fatal: true, .. } => self.active = None,
            AirPlayReply::Failed { fatal: false, .. } => {
                let _ = self.replies.send(AirPlayReply::PollMissed { epoch });
            }
            _ => {}
        }
        let _ = self.replies.send(reply);
    }
}
