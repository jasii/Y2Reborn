//! Plex playback authentication and session reporting.
use super::{encode_component, Client, Error};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Buffering,
    Playing,
    Paused,
    Stopped,
}

pub struct PlaybackReport {
    pub session: String,
    pub time_ms: u64,
    pub duration_ms: u64,
    pub state: PlaybackState,
}

impl PlaybackReport {
    fn path(&self, key: &str) -> String {
        let state = match self.state {
            PlaybackState::Buffering => "buffering",
            PlaybackState::Playing => "playing",
            PlaybackState::Paused => "paused",
            PlaybackState::Stopped => "stopped",
        };
        let mut path = format!(
            "/:/timeline?ratingKey={}&key={}&state={state}&time={}",
            encode_component(key),
            encode_component(&format!("/library/metadata/{key}")),
            self.time_ms,
        );
        if self.duration_ms > 0 {
            path.push_str(&format!("&duration={}", self.duration_ms));
        }
        path
    }
}

impl Client {
    /// Only send a temporary server token to the receiver. Keep the account token on the Y2.
    pub(super) fn receiver_token(&self) -> Result<(&str, String), Error> {
        let (base, raw) =
            self.server_request("POST", "/security/token?type=delegation&scope=all", &[])?;
        let value: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|_| Error::BadResponse("invalid delegation response".into()))?;
        let token = value
            .pointer("/MediaContainer/token")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::BadResponse("missing receiver token".into()))?;
        Ok((base, token.to_owned()))
    }

    pub fn report_playback(&self, key: &str, report: &PlaybackReport) -> Result<(), Error> {
        let headers = [format!("X-Plex-Session-Identifier: {}", report.session)];
        self.server_request("POST", &report.path(key), &headers)?;
        // A paused receiver may stop fetching segments long enough for PMS to reap the stream.
        if report.state == PlaybackState::Paused {
            let path = format!(
                "/video/:/transcode/universal/ping?session={}",
                encode_component(&report.session)
            );
            self.send_server("GET", &path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_uses_milliseconds_and_omits_unknown_duration() {
        let mut report = PlaybackReport {
            session: "s".into(),
            time_ms: 1234,
            duration_ms: 0,
            state: PlaybackState::Paused,
        };
        assert_eq!(
            report.path("4"),
            "/:/timeline?ratingKey=4&key=%2Flibrary%2Fmetadata%2F4&state=paused&time=1234"
        );
        report.state = PlaybackState::Stopped;
        report.duration_ms = 4321;
        assert!(report
            .path("4")
            .ends_with("&state=stopped&time=1234&duration=4321"));
    }
}
