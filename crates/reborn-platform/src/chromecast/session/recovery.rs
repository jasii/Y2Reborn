//! Verify the running session before reconciling any outstanding queue change.
use super::*;

fn check_media(queue: &VecDeque<Item>, expected: i64, status: &MediaStatus) -> Result<(), Loss> {
    if status.media_session_id != expected {
        return Err(Loss::TakenOver);
    }
    let Some(media) = &status.media else {
        return Err(Loss::Unreachable);
    };
    if !queue
        .iter()
        .any(|item| item.media.url == msg::base_url(&media.content_id))
    {
        return Err(Loss::TakenOver);
    }
    Ok(())
}

fn receiver_address(id: &str, devices: &[crate::cast_discovery::CastDevice]) -> Option<SocketAddr> {
    // Older advertisements can fall back to a friendly name. Only trust an explicit TXT id.
    let device = devices.iter().find(|d| {
        d.kind == crate::cast_discovery::Kind::Chromecast
            && !id.is_empty()
            && d.txt
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case("id") && value == id)
    })?;
    Some(SocketAddr::from((device.address, device.port)))
}

fn move_media(item: &mut Item, old: SocketAddr, new: SocketAddr) -> bool {
    let prefix = format!("http://{old}/");
    let rewrite = |url: &mut String| {
        if let Some(path) = url.strip_prefix(&prefix) {
            *url = format!("http://{new}/{path}");
            true
        } else {
            false
        }
    };
    for image in &mut item.media.images {
        rewrite(image);
    }
    rewrite(&mut item.media.url)
}

impl Session {
    pub(crate) fn rebind(
        &mut self,
        entry: u64,
        old: SocketAddr,
        new: SocketAddr,
    ) -> Result<(), Loss> {
        if self.load_in_flight
            || !self.can_rejoin()
            || self.queue.front().is_none_or(|item| item.entry != entry)
            || self.seen.is_none_or(|seen| seen.state == PlayerState::Idle)
        {
            return Ok(());
        }
        let mut next = self.queue.get(1).cloned();
        let next_changed = next.as_mut().is_some_and(|item| move_media(item, old, new));
        let mut current = self.queue[0].clone();
        if move_media(&mut current, old, new) {
            let autoplay = self
                .want_playing
                .map_or(self.autoplay, |(playing, _)| playing);
            let rate = self.desired_rate;
            self.load(Load {
                current,
                next,
                start_ms: self.replacement_position(),
                autoplay,
            })?;
            self.restore_rate = rate;
            Ok(())
        } else if next_changed {
            self.set_next(next)
        } else {
            Ok(())
        }
    }

    pub(crate) fn rediscover(&mut self, due: Instant) {
        if self.receiver_id.is_empty() {
            return;
        }
        let Some(bind) = crate::share::own_address() else {
            return;
        };
        let now = Instant::now();
        let until = due.min(now + Duration::from_millis(480));
        if now >= until {
            return;
        }
        let Ok(mut scan) = crate::cast_discovery::Scanner::open(bind, now) else {
            return;
        };
        while Instant::now() < until {
            let start = Instant::now();
            let wait = until
                .saturating_duration_since(start)
                .min(Duration::from_millis(120));
            if scan.step(start, wait).is_err() {
                break;
            }
            if let Some(address) = receiver_address(&self.receiver_id, &scan.directory().devices())
            {
                // This is only a candidate. rejoin still checks app, media session and URL.
                self.address = address;
                break;
            }
        }
    }

    pub(crate) fn can_rejoin(&self) -> bool {
        self.app.is_some()
            && (self.media_session.is_some() || self.load_in_flight)
            && !self.queue.is_empty()
            && !self.ended
    }

    /// A new connection asks for receiver and media status only. Do not
    /// replay a failed queue edit or a control whose outcome is unknown.
    pub(crate) fn rejoin(&mut self, deadline: Instant) -> Result<Vec<Event>, Loss> {
        let app = self.app.as_ref().ok_or(Loss::AppClosed)?;
        let media_id = self.media_session;
        let mut fresh = Self::connect(self.address, self.timing, Some(deadline))
            .map_err(|_| Loss::Unreachable)?;
        let until = deadline.min(Instant::now() + STATUS_WAIT);
        let mut events = Vec::new();
        while Instant::now() < until {
            let Some(message) = fresh.conn.receive(super::super::LISTEN)? else {
                continue;
            };
            if message.namespace == msg::NS_MEDIA {
                let Some(joined) = &fresh.app else { continue };
                if message.source != joined.transport {
                    continue;
                }
                let Payload::Text(text) = message.payload else {
                    continue;
                };
                if msg::header(&text).kind != "MEDIA_STATUS" {
                    continue;
                }
                let statuses = msg::media_statuses(&text);
                if statuses.is_empty() {
                    return Err(Loss::Unreachable);
                }
                let status = statuses
                    .into_iter()
                    .find(|s| {
                        media_id.map_or_else(
                            || {
                                self.answers_load(s, 0)
                                    && !self.retired.contains(&s.media_session_id)
                            },
                            |id| s.media_session_id == id,
                        )
                    })
                    .ok_or(Loss::TakenOver)?;
                if status
                    .extended_status
                    .as_ref()
                    .is_some_and(|s| s.player_state == "LOADING")
                {
                    return Err(Loss::Unreachable);
                }
                if let Some(id) = media_id {
                    check_media(&self.queue, id, &status)?;
                } else if !self.load_in_flight
                    || !self.answers_load(&status, 0)
                    || self.retired.contains(&status.media_session_id)
                    || !matches!(
                        status.player_state.as_str(),
                        "PLAYING" | "BUFFERING" | "PAUSED"
                    )
                {
                    // Lost LOAD acknowledgement: only adopt the requested item
                    // in this same app session. Never replay the LOAD.
                    return Err(Loss::TakenOver);
                }
                self.conn = fresh.conn;
                self.app = fresh.app;
                self.request = self.request.max(fresh.request);
                self.load_request = 0;
                self.heard = true;
                self.missed = 0;
                self.last_ping = Instant::now();
                if status.idle_reason.as_deref() != Some("ERROR") {
                    self.pending_seek = None;
                }
                let before = events.len();
                self.media_status(status, 0, &mut events)?;
                // Receiver volume alone never confirms a media session. An idle
                // seek error may already have started our single recovery load.
                if events.len() == before && !self.load_in_flight {
                    return Err(Loss::Unreachable);
                }
                if !self.load_in_flight && self.idle_since.is_none() {
                    self.reconcile_edit()?;
                }
                if let std::net::IpAddr::V4(ip) = self.address.ip() {
                    if events.iter().any(|e| matches!(e, Event::Status(_))) {
                        events.insert(0, Event::VerifiedPeer(ip));
                    }
                }
                return Ok(events);
            }
            fresh.handle(message, &mut events)?;
            if fresh.status_pending.is_none() {
                let current = fresh.app.as_ref().ok_or(Loss::AppClosed)?;
                if current.session != app.session {
                    return Err(Loss::TakenOver);
                }
            }
        }
        Err(Loss::Unreachable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_player_urls_move_with_the_listener() {
        let old = SocketAddr::from(([192, 168, 1, 3], 1234));
        let new = SocketAddr::from(([192, 168, 1, 4], 5678));
        let mut item = Item {
            entry: 3,
            media: msg::Media {
                url: format!("http://{old}/token/3.mp3"),
                images: vec![
                    format!("http://{old}/token/4.jpg"),
                    "https://other/cover".into(),
                ],
                ..Default::default()
            },
        };
        assert!(move_media(&mut item, old, new));
        assert_eq!(item.media.url, format!("http://{new}/token/3.mp3"));
        assert_eq!(item.media.images[0], format!("http://{new}/token/4.jpg"));
        assert_eq!(item.media.images[1], "https://other/cover");
        assert!(!move_media(&mut item, old, new));
    }

    #[test]
    fn rediscovery_requires_an_explicit_id_and_cast_service() {
        use crate::cast_discovery::{CastDevice, Kind};
        let mut d = CastDevice {
            id: "speaker".into(),
            name: "speaker".into(),
            address: [192, 168, 1, 45].into(),
            port: 8009,
            kind: Kind::Chromecast,
            txt: vec![],
            raop_port: None,
            airplay_video: None,
        };
        let found = |d: &CastDevice| receiver_address("speaker", std::slice::from_ref(d));
        assert_eq!(found(&d), None);
        d.txt.push(("id".into(), "other".into()));
        assert_eq!(found(&d), None);
        d.txt[0].1 = "speaker".into();
        assert_eq!(found(&d), Some(SocketAddr::from((d.address, d.port))));
        d.kind = Kind::AirPlay2;
        assert_eq!(found(&d), None);
    }

    #[test]
    fn recovery_needs_the_same_session_and_a_known_url() {
        let queue = VecDeque::from([Item {
            entry: 7,
            media: msg::Media {
                url: "http://player/song".into(),
                ..Default::default()
            },
        }]);
        let mut status = MediaStatus {
            media_session_id: 42,
            ..Default::default()
        };
        assert_eq!(check_media(&queue, 42, &status), Err(Loss::Unreachable));
        status.media = Some(msg::MediaInfo {
            tracks: None,
            content_id: queue[0].media.url.clone(),
        });
        assert_eq!(check_media(&queue, 42, &status), Ok(()));
        assert_eq!(check_media(&queue, 43, &status), Err(Loss::TakenOver));
        status.media = Some(msg::MediaInfo {
            tracks: None,
            content_id: "other".into(),
        });
        assert_eq!(check_media(&queue, 42, &status), Err(Loss::TakenOver));
    }
}
