//! AirPlay video v2 remote control for receivers without the HTTP player.
//! Wire format and LG interoperability notes: https://github.com/postlund/pyatv/pull/2941
use super::{
    airplay2::pairing,
    bplist::{self, Value},
    check_status, Duration, PlaybackInfo, VideoControl,
};
use crate::raop::rtsp::Request;
use std::time::Instant;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Ignored,
    State,
    Reply,
}

pub(super) struct Remote {
    stream: i64,
    item: String,
    message: i64,
    info: PlaybackInfo,
}

fn time(ms: u64, scale: i64) -> Value {
    Value::dict(vec![
        ("flags", Value::Int(i64::from(scale != 0))),
        (
            "value",
            Value::Int((ms.min(i64::MAX as u64) as i64).saturating_mul(scale / 1000)),
        ),
        ("epoch", Value::Int(0)),
        ("timescale", Value::Int(scale)),
    ])
}

fn millis(t: &Value) -> Option<u64> {
    let scale = t.get("timescale")?.as_int()?;
    let value = t.get("value")?.as_int()?;
    if scale <= 0 || value < 0 || t.get("flags").and_then(Value::as_int) == Some(0) {
        return None;
    }
    u64::try_from(i128::from(value) * 1000 / i128::from(scale)).ok()
}

fn movie(url: &str, id: &str, start: u64) -> Value {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let hls = path.ends_with(".m3u8") || path.ends_with(".m3u");
    let mut fields = vec![
        ("uuid", Value::text(id)),
        ("Content-Location", Value::text(url)),
        (
            "mediaType",
            Value::text(if hls { "streaming" } else { "file" }),
        ),
        ("clientBundleID", Value::text("org.y2reborn.player")),
        ("referenceRestrictions", Value::Int(3)),
        ("playbackRestrictions", Value::Int(0)),
        ("supportsIntegratedTimeline", Value::Bool(false)),
        ("snapTimeToPausePlayback", Value::Bool(false)),
        ("allowedCommonMediaClientDataKeys", Value::Int(0)),
    ];
    if hls {
        fields.push(("timeToPausePlayback", time(0, 0)));
        fields.push(("timeToPauseBuffering", time(0, 0)));
    }
    if !hls || start > 0 {
        fields.push(("Start-Position", time(start, 1_000_000_000)));
    }
    Value::dict(fields)
}

fn decode_event(body: &[u8]) -> Option<Value> {
    let outer = bplist::decode(body).ok()?;
    let data = outer.get("params")?.get("data")?.as_data()?;
    bplist::decode(data).ok()
}

// Some receivers omit identity. Reject a contradiction wherever the receiver supplies it.
fn matches_item(event: &Value, expected: &str) -> bool {
    [Some(event), event.get("info"), event.get("params")]
        .into_iter()
        .flatten()
        .all(|data| {
            [
                data.get("item").and_then(|i| i.get("uuid")),
                data.get("itemUUID"),
                data.get("itemUuid"),
            ]
            .into_iter()
            .flatten()
            .all(|id| {
                id.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(expected))
            })
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Terminal {
    Ended,
    Stopped,
    Failed,
}

#[cfg(test)]
fn terminal_event(body: &[u8]) -> Option<Terminal> {
    terminal_for(body, "movie")
}

/// Only natural completion should advance the queue.
pub(crate) fn terminal_for(body: &[u8], item: &str) -> Option<Terminal> {
    let event = decode_event(body)?;
    if !matches_item(&event, item) {
        return None;
    }
    match (event.get("type")?.as_str()?, event.get("name")?.as_str()?) {
        ("notification", "itemPlayedToEnd") => Some(Terminal::Ended),
        ("playbackState", "stopped") => Some(
            if event.get("reason").and_then(Value::as_str) == Some("ended") {
                Terminal::Ended
            } else {
                Terminal::Stopped
            },
        ),
        ("playbackState", "failed" | "error") => Some(Terminal::Failed),
        _ => None,
    }
}

impl Remote {
    pub(super) fn start(
        c: &mut VideoControl,
        url: &str,
        start: u64,
        duration: u64,
    ) -> Result<Option<Self>, String> {
        if !c.client().has_events() {
            return Err("AirPlay video requires a receiver event channel".into());
        }
        if c.info.device_id.is_empty() {
            return Err("AirPlay video missing receiver ID".into());
        }
        let id = || {
            pairing::uuid()
                .map(|id| id.to_ascii_uppercase())
                .map_err(|e| e.text())
        };
        let channel = Value::dict(vec![
            ("type", Value::Int(130)),
            ("controlType", Value::Int(1)),
            (
                "channelID",
                Value::text(&format!("{}-RCS-2", c.info.device_id)),
            ),
            ("clientUUID", Value::String(id()?)),
            (
                "clientTypeUUID",
                Value::text("A6B27562-B43A-4F2D-B75F-82391E250194"),
            ),
        ]);
        let setup = Value::dict(vec![("streams", Value::Array(vec![channel]))]);
        // No media command has been sent at this point. Only an explicit
        // unsupported SETUP permits the caller to choose legacy playback.
        let response = match c.video_stream(&setup) {
            Err(super::airplay2::Error::Refused {
                status: 404 | 405 | 461 | 501,
                ..
            }) => return Ok(None),
            result => result.map_err(|e| format!("AirPlay video control: {}", e.text()))?,
        };
        let stream = response
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|s| s.first())
            .and_then(|s| s.get("streamID"))
            .and_then(Value::as_int)
            .ok_or("AirPlay video missing stream ID")?;
        let mut v = Self {
            stream,
            item: id()?,
            message: 0,
            info: PlaybackInfo {
                position_ms: start,
                duration_ms: duration,
                ..Default::default()
            },
        };
        c.client().expect_video(&v.item);
        v.send(
            c,
            "insertPlayQueueItem",
            vec![("item", movie(url, &v.item, start))],
        )?;
        v.send(
            c,
            "setProperty",
            vec![
                ("property", Value::text("actionAtItemEnd")),
                ("value", Value::Int(1)),
            ],
        )?;
        v.rate(c, true)?;
        Ok(Some(v))
    }

    fn send(
        &self,
        c: &mut VideoControl,
        kind: &str,
        mut fields: Vec<(&str, Value)>,
    ) -> Result<(), String> {
        fields.push(("type", Value::text(kind)));
        let data = Value::Data(bplist::encode(&Value::dict(fields)));
        let body = Value::dict(vec![("params", Value::dict(vec![("data", data)]))]);
        let reply = c
            .client()
            .call(Request {
                method: "POST",
                uri: "/command",
                headers: vec![("X-Apple-StreamID", self.stream.to_string())],
                body: Some(("application/x-apple-binary-plist", bplist::encode(&body))),
            })
            .map_err(|e| format!("AirPlay {kind}: {e}"))?;
        check_status(kind, reply).map(|_| ())
    }

    pub(super) fn rate(&mut self, c: &mut VideoControl, play: bool) -> Result<(), String> {
        self.send(
            c,
            "setRate",
            vec![("rate", Value::Real(if play { 1.0 } else { 0.0 }))],
        )?;
        self.info.paused = !play;
        Ok(())
    }

    pub(super) fn seek(&mut self, c: &mut VideoControl, ms: u64) -> Result<(), String> {
        self.message += 1;
        self.send(
            c,
            "seek",
            vec![
                ("kind", Value::text("request")),
                ("messageID", Value::Int(self.message)),
                ("item", Value::dict(vec![("uuid", Value::text(&self.item))])),
                ("time", time(ms, 1000)),
            ],
        )
    }

    fn event(&mut self, body: &[u8]) -> Result<Event, String> {
        let Some(event) = decode_event(body) else {
            return Ok(Event::Ignored);
        };
        if !matches_item(&event, &self.item) {
            return Ok(Event::Ignored);
        }
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = event
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let data = match kind {
            "seek"
                if event.get("kind").and_then(Value::as_str) == Some("response")
                    && event.get("messageID").and_then(Value::as_int)
                        == self.message.checked_sub(1) =>
            {
                self.info.seek_ack_ms = event.get("position").and_then(millis);
                return Ok(Event::Ignored);
            }
            "playbackInfo" => {
                if event
                    .get("messageID")
                    .and_then(Value::as_int)
                    .is_some_and(|id| id != self.message)
                {
                    return Ok(Event::Ignored);
                }
                event.get("info").unwrap_or(&event)
            }
            "playbackState" => event.get("params").unwrap_or(&event),
            "notification" if name == "itemPlayedToEnd" => {
                self.info.ended = true;
                return Ok(Event::Reply);
            }
            _ => return Ok(Event::Ignored),
        };
        let state = data
            .get("playbackState")
            .and_then(Value::as_str)
            .unwrap_or(name);
        match state {
            "loading" | "buffering" => self.info.active = false,
            "playing" | "paused" => {
                self.info.active = true;
                self.info.paused = state == "paused";
            }
            "stopped" if event.get("reason").and_then(Value::as_str) == Some("ended") => {
                self.info.ended = true
            }
            "stopped" | "failed" | "error" => {
                self.info.failed = state != "stopped";
                self.info.stopped = true;
                return Ok(Event::Reply);
            }
            _ => return Ok(Event::Ignored),
        }
        self.info.has_rate = matches!(state, "playing" | "paused");
        if data.get("readyToPlay").and_then(Value::as_bool) == Some(false) {
            self.info.active = false;
        }
        self.info.loading = !self.info.active && !self.info.ended;
        let position = data.get("position").and_then(millis);
        self.info.has_position = position.is_some();
        if let Some(pos) = position {
            self.info.position_ms = pos;
        }
        if let Some(duration) = data.get("duration").and_then(millis).filter(|n| *n > 0) {
            self.info.duration_ms = duration;
        }
        Ok(if kind == "playbackInfo" || self.info.ended {
            Event::Reply
        } else {
            Event::State
        })
    }

    pub(super) fn poll(&mut self, c: &mut VideoControl) -> Result<PlaybackInfo, String> {
        self.message += 1;
        self.info.seek_ack_ms = None;
        self.send(
            c,
            "playbackInfo",
            vec![
                ("kind", Value::text("request")),
                ("messageID", Value::Int(self.message)),
            ],
        )?;
        let deadline = Instant::now() + Duration::from_millis(850);
        let mut received = false;
        while let Some(body) = c
            .client()
            .notification(deadline.saturating_duration_since(Instant::now()))
        {
            match self.event(&body)? {
                Event::Reply => return Ok(self.info.clone()),
                Event::State => received = true,
                Event::Ignored => {}
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        if received {
            Ok(self.info.clone())
        } else {
            Err("AirPlay video status timed out".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(event: Value) -> Vec<u8> {
        let params = Value::dict(vec![("data", Value::Data(bplist::encode(&event)))]);
        bplist::encode(&Value::dict(vec![("params", params)]))
    }

    #[test]
    fn recognizes_an_independent_binary_plist() {
        // Python plistlib, binary format, params.data contains a second plist
        // with type notification and name itemPlayedToEnd.
        let bytes = &[
            98, 112, 108, 105, 115, 116, 48, 48, 209, 1, 2, 86, 112, 97, 114, 97, 109, 115, 209, 3,
            4, 84, 100, 97, 116, 97, 79, 16, 91, 98, 112, 108, 105, 115, 116, 48, 48, 210, 1, 2, 3,
            4, 84, 110, 97, 109, 101, 84, 116, 121, 112, 101, 95, 16, 15, 105, 116, 101, 109, 80,
            108, 97, 121, 101, 100, 84, 111, 69, 110, 100, 92, 110, 111, 116, 105, 102, 105, 99,
            97, 116, 105, 111, 110, 8, 13, 18, 23, 41, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0,
            5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 54, 8, 11, 18, 21, 26, 0, 0, 0, 0, 0,
            0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120,
        ];
        assert_eq!(terminal_event(bytes), Some(Terminal::Ended));
    }

    #[test]
    fn only_current_status_and_explicit_completion_change_playback() {
        let mut remote = Remote {
            stream: 7,
            item: "movie".into(),
            message: 3,
            info: PlaybackInfo::default(),
        };
        let state = |name| {
            wrap(Value::dict(vec![
                ("type", Value::text("playbackState")),
                ("name", Value::text(name)),
            ]))
        };
        assert_eq!(remote.event(&state("paused")).unwrap(), Event::State);
        assert!(remote.info.active && remote.info.paused);
        let late = wrap(Value::dict(vec![
            ("type", Value::text("playbackInfo")),
            ("messageID", Value::Int(2)),
            ("playbackState", Value::text("playing")),
            ("position", time(3000, 1000)),
        ]));
        assert_eq!(remote.event(&late).unwrap(), Event::Ignored);
        assert!(remote.info.paused);
        assert_eq!(remote.info.position_ms, 0);
        assert_eq!(terminal_event(&state("failed")), Some(Terminal::Failed));
        assert_eq!(terminal_event(&state("stopped")), Some(Terminal::Stopped));
        assert_eq!(remote.event(&state("stopped")).unwrap(), Event::Reply);
        assert!(remote.info.stopped);
        remote.info.stopped = false;
        assert!(!remote.info.ended);
        let done = wrap(Value::dict(vec![
            ("type", Value::text("notification")),
            ("name", Value::text("itemPlayedToEnd")),
        ]));
        assert_eq!(terminal_event(&done), Some(Terminal::Ended));
        assert_eq!(remote.event(&done).unwrap(), Event::Reply);
        assert!(remote.info.ended);
    }
}

#[cfg(test)]
mod review_ap {
    use super::*;
    fn event(fields: Vec<(&str, Value)>) -> Vec<u8> {
        let params = Value::dict(vec![(
            "data",
            Value::Data(bplist::encode(&Value::dict(fields))),
        )]);
        bplist::encode(&Value::dict(vec![("params", params)]))
    }
    #[test]
    fn other_item_end() {
        let mut remote = Remote {
            stream: 7,
            item: "movie".into(),
            message: 3,
            info: Default::default(),
        };
        let data = event(vec![
            ("type", Value::text("notification")),
            ("name", Value::text("itemPlayedToEnd")),
            ("item", Value::dict(vec![("uuid", Value::text("other"))])),
        ]);
        assert_eq!(terminal_for(&data, "movie"), None);
        remote.event(&data).unwrap();
        assert!(!remote.info.ended, "foreign item completion accepted");
    }
    #[test]
    fn other_item_status() {
        let mut remote = Remote {
            stream: 7,
            item: "movie".into(),
            message: 3,
            info: Default::default(),
        };
        let data = event(vec![
            ("type", Value::text("playbackInfo")),
            ("messageID", Value::Int(3)),
            (
                "info",
                Value::dict(vec![
                    ("item", Value::dict(vec![("uuid", Value::text("other"))])),
                    ("playbackState", Value::text("playing")),
                    ("position", time(33000, 1000)),
                ]),
            ),
        ]);
        remote.event(&data).unwrap();
        assert!(!remote.info.active, "foreign playbackInfo accepted");
    }
}
