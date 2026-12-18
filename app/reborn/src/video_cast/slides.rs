//! Retain the receiver-restricted HTTP host only while its slide is selected.
use super::{still, AirPlayReply, AirPlayVideo, Ipv4Addr, Sender, VideoHints};
use reborn_platform::immich::PhotoHost;

pub(super) struct Slide {
    host: PhotoHost,
    shown: bool,
    misses: u8,
    waiting: u8,
}

pub(super) fn display(
    client: &mut AirPlayVideo,
    address: Ipv4Addr,
    jpeg: &[u8],
    hints: &VideoHints,
    previous: Option<Slide>,
) -> Result<Option<Slide>, String> {
    if previous.is_none() && client.try_photo(jpeg)? {
        return Ok(None);
    }
    let (w, h, rgba) = crate::immich::photos::decode_cast(jpeg, "image/jpeg")?;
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
    Ok(Some(Slide {
        host,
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
                let _ = replies.send(AirPlayReply::PhotoVideo(epoch, client.uses_queue()));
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
