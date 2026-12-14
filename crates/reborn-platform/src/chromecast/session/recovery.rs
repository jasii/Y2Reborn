//! Restore an existing receiver session without launching an app or loading media.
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

impl Session {
    pub(crate) fn can_rejoin(&self) -> bool {
        self.app.is_some()
            && self.media_session.is_some()
            && !self.queue.is_empty()
            && !self.load_in_flight
            && !self.ended
    }

    /// A new connection asks for receiver and media status only. Do not
    /// replay a failed queue edit or a control whose outcome is unknown.
    pub(crate) fn rejoin(&mut self, deadline: Instant) -> Result<Vec<Event>, Loss> {
        let app = self.app.as_ref().ok_or(Loss::AppClosed)?;
        let media_id = self.media_session.ok_or(Loss::AppClosed)?;
        let mut fresh = Self::open(self.address, self.timing).map_err(|_| Loss::Unreachable)?;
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
                let status = msg::media_statuses(&text)
                    .into_iter()
                    .next()
                    .ok_or(Loss::AppClosed)?;
                check_media(&self.queue, media_id, &status)?;
                self.conn = fresh.conn;
                self.app = fresh.app;
                self.request = fresh.request;
                self.heard = true;
                self.missed = 0;
                self.last_ping = Instant::now();
                self.queue_edit = None;
                self.pending_next = None;
                self.want_seek = None;
                self.want_playing = None;
                self.media_status(status, 0, &mut events)?;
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
            content_id: queue[0].media.url.clone(),
        });
        assert_eq!(check_media(&queue, 42, &status), Ok(()));
        assert_eq!(check_media(&queue, 43, &status), Err(Loss::TakenOver));
        status.media = Some(msg::MediaInfo {
            content_id: "other".into(),
        });
        assert_eq!(check_media(&queue, 42, &status), Err(Loss::TakenOver));
    }
}
