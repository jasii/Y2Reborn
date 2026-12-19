//! Retain the receiver-restricted HTTP host only while its slide is selected.
use super::Pairing;
use super::{still, AirPlayReply, AirPlayVideo, Ipv4Addr, Sender, VideoHints};
use reborn_platform::cast_discovery::PhotoMode;
use reborn_platform::immich::PhotoHost;

pub(super) enum Display {
    Jpeg(PhotoMode, u64),
    Mirror(Box<Mirror>),
    Still(Slide),
}

impl Display {
    pub fn mode(&self) -> PhotoMode {
        match self {
            Self::Jpeg(mode, _) => *mode,
            Self::Mirror(m) => m.hints.photo_mode,
            Self::Still(s) => s.mode,
        }
    }
}

pub(super) struct Mirror {
    hints: VideoHints,
    address: Ipv4Addr,
    startup: Option<Vec<u8>>,
    pub detail: String,
    picture: still::Picture,
    feedback: bool,
    pub pairing: Option<Pairing>,
    alternate: bool,
}
impl Mirror {
    pub fn tick(&mut self, client: &mut AirPlayVideo) -> Result<Option<Display>, String> {
        self.feedback = !self.feedback;
        let refresh = if let Some(jpeg) = self.startup.take() {
            match client.probe_screen(self.pairing.as_ref())? {
                Some(refresh) => refresh,
                None => {
                    let image = crate::immich::photos::decode_cast(&jpeg, "image/jpeg")?;
                    let reason = client.screen_reason().unwrap_or("Screen dropped");
                    let detail = format!("{} • {reason}", self.detail);
                    return clip(client, self.address, &self.hints, image, None, detail).map(Some);
                }
            }
        } else {
            client.screen_heartbeat(self.feedback)?
        };
        if refresh {
            self.picture.next_id();
            self.alternate = !self.alternate;
            let p = &self.picture;
            client.refresh_photo(&p.config, p.size, &p.data)?;
        }
        Ok(None)
    }
}

pub(super) struct Slide {
    host: PhotoHost,
    mode: PhotoMode,
    detail: String,
    shown: bool,
    misses: u8,
    waiting: u8,
}

fn native_first(mode: PhotoMode, confirmed: bool, can_mirror: bool, flags: u64) -> bool {
    match mode {
        PhotoMode::Automatic => confirmed || !can_mirror || flags & ((1 << 1) | (1 << 13)) != 0,
        PhotoMode::Native => true,
        _ => false,
    }
}

pub(super) fn display(
    client: &mut AirPlayVideo,
    address: Ipv4Addr,
    jpeg: Vec<u8>,
    hints: &VideoHints,
    previous: Option<Display>,
    pairing: Option<&Pairing>,
) -> Result<Display, String> {
    let flags = client.photo_flags(hints);
    let mirror = client.mirroring() || client.can_mirror_photo(hints);
    let mode = hints.photo_mode;
    let mut detail = match &previous {
        Some(Display::Still(s)) => s.detail.clone(),
        Some(Display::Mirror(m)) => m.detail.clone(),
        _ if mode != PhotoMode::Automatic => "Manual".into(),
        _ => "JPEG unlisted".into(),
    };
    if matches!(previous, None | Some(Display::Jpeg(..)))
        && (previous.is_some() || native_first(mode, hints.native_confirmed, mirror, flags))
    {
        if client.try_photo(&jpeg)? {
            return Ok(Display::Jpeg(mode, flags));
        }
        if let Some((http, last)) = client.photo_status() {
            detail = if http == last {
                format!("JPEG {http}")
            } else {
                format!("JPEG {http}/{last}")
            };
        }
        if mode == PhotoMode::Native {
            return Err(detail);
        }
    }
    if mode == PhotoMode::Mirror && !mirror {
        return Err("Screen unavailable".into());
    }
    let (w, h, rgba) = crate::immich::photos::decode_cast(&jpeg, "image/jpeg")?;
    if mode != PhotoMode::Video && !matches!(previous, Some(Display::Still(_))) && mirror {
        let probe = mode == PhotoMode::Automatic
            && match &previous {
                Some(Display::Mirror(m)) => m.startup.is_some(),
                _ => true,
            };
        let alternate = matches!(&previous,Some(Display::Mirror(m)) if !m.alternate);
        drop(previous);
        let mut picture = still::Picture::new(w, h, &rgba)?;
        if alternate {
            picture.next_id();
        }
        if client.mirror_photo(&picture.config, picture.size, &picture.data, pairing)? {
            return Ok(Display::Mirror(Box::new(Mirror {
                hints: hints.clone(),
                address,
                detail,
                startup: probe.then_some(jpeg),
                picture,
                alternate,
                feedback: false,
                pairing: pairing.cloned(),
            })));
        }
        drop(picture);
        let reason = client.screen_reason().unwrap_or("Screen failed");
        if mode == PhotoMode::Mirror {
            return Err(reason.into());
        }
        return clip(
            client,
            address,
            hints,
            (w, h, rgba),
            None,
            format!("{detail} • {reason}"),
        );
    }
    let prior = match previous {
        Some(Display::Still(slide)) => Some(slide),
        _ => None,
    };
    clip(client, address, hints, (w, h, rgba), prior, detail)
}

fn clip(
    client: &mut AirPlayVideo,
    address: Ipv4Addr,
    hints: &VideoHints,
    (w, h, rgba): (u32, u32, Vec<u8>),
    previous: Option<Slide>,
    detail: String,
) -> Result<Display, String> {
    let bytes = still::encode(w, h, &rgba)?;
    drop(rgba);
    // Publishing replaces the old unpredictable path under the same lock.
    let host = match previous {
        Some(slide) => slide.host,
        None => PhotoHost::start()?,
    };
    let url = host
        .publish(address, bytes, "video/mp4")
        .ok_or("Cannot share photo with TV")?;
    client.play_movie(&url, 0, u64::from(still::SECONDS) * 1000, hints)?;
    Ok(Display::Still(Slide {
        host,
        mode: hints.photo_mode,
        detail,
        shown: false,
        misses: 0,
        waiting: 0,
    }))
}

impl Slide {
    pub(super) fn poll_interval(&self) -> std::time::Duration {
        // Acknowledge first display promptly. An unchanged picture needs no
        // playback clock updates, only a periodic liveness check.
        if !self.shown && self.waiting < 2 && self.misses == 0 {
            std::time::Duration::from_millis(600)
        } else if self.shown && self.misses == 0 {
            std::time::Duration::from_secs(8)
        } else {
            std::time::Duration::from_secs(3)
        }
    }

    pub(super) fn tick(
        &mut self,
        epoch: u64,
        client: &mut AirPlayVideo,
        replies: &Sender<AirPlayReply>,
    ) -> Result<(), String> {
        let info = match client.playback_info() {
            Ok(info) => {
                self.misses = 0;
                info
            }
            Err(e) => {
                self.misses += 1;
                if self.misses >= 4 {
                    return Err(e);
                }
                return Ok(());
            }
        };
        if info.failed || info.stopped || info.ended {
            return Err("AirPlay photo ended".into());
        }
        if !self.shown {
            if info.active {
                self.shown = true;
                let _ = replies.send(AirPlayReply::PhotoFallback(
                    epoch,
                    if client.uses_queue() {
                        "Play queue"
                    } else {
                        "HTTP video"
                    },
                    self.detail.clone(),
                ));
            } else {
                self.waiting += 1;
                if self.waiting >= 7 {
                    return Err("TV did not open photo".into());
                }
            }
        }
        Ok(())
    }
}

#[test]
fn automatic_keeps_lg_and_unknown_devices_native_first() {
    use PhotoMode::*;
    assert!(native_first(Automatic, false, false, 1 << 7));
    assert!(native_first(Automatic, false, false, 0));
    assert!(!native_first(Automatic, false, true, 1 << 7));
    assert!(native_first(Automatic, true, true, 1 << 7));
    assert!(native_first(Automatic, false, true, 130));
    assert!(native_first(Native, false, true, 128));
    assert!(!native_first(Video, true, false, 2));
    assert!(!native_first(Mirror, true, true, 130));
}
