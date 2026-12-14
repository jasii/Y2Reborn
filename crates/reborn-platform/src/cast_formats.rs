//! What a Chromecast can play, and how a song is described to it.
//!
//! A Chromecast decodes MP3, AAC, FLAC, Vorbis, Opus and WAV (PCM). It cannot play ALAC, APE,
//! WavPack, AIFF or the Windows formats. Reborn can serve local and Audiobookshelf files
//! as decoded PCM when direct play fails this check. Navidrome can convert on the server.
//! The decision is made from the codec the library scan recorded (FFmpeg's name) and
//! the file's extension, which the receiver also reads its container from.
use crate::navidrome::StreamQuality;
use std::path::Path;

/// A file the receiver can play: the content type it is told, and the extension it is served under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Playable {
    pub content_type: &'static str,
    pub extension: &'static str,
}

/// A file the receiver cannot play; `label` names the format for the listener ("ALAC").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub label: String,
}

impl Refused {
    /// What the player says.
    pub fn message(&self) -> String {
        format!("Can't cast {} files", self.label)
    }
}

fn playable(content_type: &'static str, extension: &'static str) -> Playable {
    Playable {
        content_type,
        extension,
    }
}

/// The content type and the extension a file of this extension is served under.
fn by_extension(extension: &str) -> Option<Playable> {
    Some(match extension {
        "mp3" => playable("audio/mpeg", "mp3"),
        "m4a" => playable("audio/mp4", "m4a"),
        "m4b" => playable("audio/mp4", "m4b"),
        "aac" => playable("audio/aac", "aac"),
        "flac" => playable("audio/flac", "flac"),
        "ogg" => playable("audio/ogg", "ogg"),
        "oga" => playable("audio/ogg", "oga"),
        "opus" => playable("audio/ogg", "opus"),
        "wav" => playable("audio/wav", "wav"),
        _ => return None,
    })
}

/// The `Playable` for a content type of a [`StreamPlan`]: what the server hands out is served
/// under the extension that goes with it.
pub fn playable_of(content_type: &'static str) -> Playable {
    let extension = match content_type {
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/flac" => "flac",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        _ => "mp3",
    };
    playable(content_type, extension)
}

/// How a format is named in "Can't cast <format> files".
fn label_of(codec: &str, extension: &str) -> String {
    let name = match codec {
        "alac" => "ALAC",
        "ape" => "APE",
        "wavpack" => "WavPack",
        "wmav1" | "wmav2" | "wmapro" | "wmalossless" => "WMA",
        "" => "",
        other if other.starts_with("pcm_") && matches!(extension, "aif" | "aiff" | "aifc") => {
            "AIFF"
        }
        _ => "",
    };
    if !name.is_empty() {
        name.to_owned()
    } else if !extension.is_empty() {
        extension.to_ascii_uppercase()
    } else if !codec.is_empty() {
        codec.to_ascii_uppercase()
    } else {
        "this".to_owned()
    }
}

/// Whether a local file can be cast, from the scan's `codec` and the file's name.
pub fn local(codec: &str, path: &Path) -> Result<Playable, Refused> {
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let codec = codec.to_ascii_lowercase();
    let refused = || Refused {
        label: label_of(&codec, &extension),
    };
    let found = by_extension(&extension).ok_or_else(refused)?;
    let codec_fits = match codec.as_str() {
        // A codec the scan did not name: the extension is all there is.
        "" => true,
        "mp3" => found.extension == "mp3",
        // Only AAC: an .m4a may hold ALAC, which the receiver cannot decode.
        "aac" => matches!(found.extension, "m4a" | "m4b" | "aac"),
        "flac" => found.extension == "flac",
        "vorbis" => matches!(found.extension, "ogg" | "oga"),
        "opus" => matches!(found.extension, "ogg" | "oga" | "opus"),
        other => other.starts_with("pcm_") && found.extension == "wav",
    };
    if codec_fits {
        Ok(found)
    } else {
        Err(refused())
    }
}

/// Whether a streamed Audiobookshelf file can be cast, from its extension or codec.
pub fn audiobookshelf(ext_or_codec: &str) -> Result<Playable, Refused> {
    let raw = ext_or_codec.trim_start_matches('.').to_ascii_lowercase();
    let ext = match raw.as_str() {
        "mp4" => "m4a",
        "vorbis" => "ogg",
        "mpeg" => "mp3",
        other => other,
    };
    by_extension(ext).ok_or_else(|| Refused {
        label: label_of(&raw, &raw),
    })
}

/// What the server is asked for when a Navidrome song goes to a receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamPlan {
    /// The file as it is stored.
    Original { content_type: &'static str },
    /// A transcode: `format` and `kbps` go to the `stream` call.
    Convert {
        format: &'static str,
        kbps: u32,
        content_type: &'static str,
    },
}

/// Above this an `.m4a` is taken for ALAC (AAC stops at 320 kbit/s).
const ALAC_FROM_KBPS: u64 = 400;

/// The stream to ask for. The Navidrome quality setting applies; an original the receiver
/// cannot play (ALAC, APE, WavPack, AIFF, anything unknown) becomes MP3 320. An `.m4a` whose
/// bit rate is not known is converted too, unless `codec` (when the scan named one) says AAC.
pub fn navidrome(
    suffix: &str,
    codec: &str,
    bitrate_bps: u64,
    quality: StreamQuality,
) -> StreamPlan {
    if let Some((format, kbps)) = quality.transcode() {
        let content_type = if format == "mp3" {
            "audio/mpeg"
        } else {
            "audio/ogg"
        };
        // Navidrome returns the original for a matching format within the bitrate cap.
        // Request it explicitly so the proxy uses byte ranges instead of timeOffset.
        if suffix.eq_ignore_ascii_case(format)
            && (1..=u64::from(kbps) * 1000).contains(&bitrate_bps)
        {
            return StreamPlan::Original { content_type };
        }
        return StreamPlan::Convert {
            format,
            kbps,
            content_type,
        };
    }
    let suffix = suffix.to_ascii_lowercase();
    let is_m4a = matches!(suffix.as_str(), "m4a" | "mp4" | "m4b");
    let aac = codec.eq_ignore_ascii_case("aac");
    let known_low = codec.is_empty() && (1..=ALAC_FROM_KBPS * 1000).contains(&bitrate_bps);
    let content_type = if is_m4a && (aac || known_low) {
        Some("audio/mp4")
    } else if is_m4a {
        None
    } else {
        by_extension(&suffix).map(|found| found.content_type)
    };
    match content_type {
        Some(content_type) => StreamPlan::Original { content_type },
        None => StreamPlan::Convert {
            format: "mp3",
            kbps: 320,
            content_type: "audio/mpeg",
        },
    }
}

/// The content type to give for a station: from its codec, else from the address.
pub fn station(codec: &str, url: &str) -> &'static str {
    let lower = url.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    if path.ends_with(".m3u8") {
        return "application/x-mpegurl";
    }
    match codec.to_ascii_lowercase().as_str() {
        "aac" | "aac+" | "aacp" => "audio/aac",
        "ogg" | "opus" | "vorbis" => "audio/ogg",
        "flac" => "audio/flac",
        "mp3" | "mpeg" => "audio/mpeg",
        _ if path.ends_with(".aac") => "audio/aac",
        _ if path.ends_with(".ogg") || path.ends_with(".opus") => "audio/ogg",
        _ => "audio/mpeg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn local_of(codec: &str, name: &str) -> Result<Playable, Refused> {
        local(codec, &PathBuf::from(name))
    }

    #[test]
    fn the_formats_a_chromecast_plays_are_accepted() {
        let ok = |codec, name, kind| {
            assert_eq!(
                local_of(codec, name).map(|p| p.content_type),
                Ok(kind),
                "{name}"
            );
        };
        ok("mp3", "/m/a.mp3", "audio/mpeg");
        ok("aac", "/m/a.m4a", "audio/mp4");
        ok("aac", "/m/a.AAC", "audio/aac");
        ok("flac", "/m/a.flac", "audio/flac");
        ok("vorbis", "/m/a.ogg", "audio/ogg");
        ok("opus", "/m/a.opus", "audio/ogg");
        ok("opus", "/m/a.ogg", "audio/ogg");
        ok("pcm_s16le", "/m/a.wav", "audio/wav");
        ok("pcm_s24le", "/m/a.wav", "audio/wav");
        ok("", "/m/a.flac", "audio/flac");
    }

    #[test]
    fn alac_in_an_m4a_is_refused_by_its_codec() {
        let refused = local_of("alac", "/m/a.m4a");
        assert_eq!(refused.as_ref().map_err(|r| r.label.as_str()), Err("ALAC"));
        assert_eq!(
            refused.err().map(|r| r.message()),
            Some("Can't cast ALAC files".to_owned())
        );
    }

    #[test]
    fn the_other_formats_are_refused_by_name() {
        let label = |codec, name| local_of(codec, name).err().map(|r| r.label);
        assert_eq!(label("ape", "/m/a.ape"), Some("APE".into()));
        assert_eq!(label("wavpack", "/m/a.wv"), Some("WavPack".into()));
        assert_eq!(label("pcm_s16be", "/m/a.aiff"), Some("AIFF".into()));
        assert_eq!(label("wmav2", "/m/a.wma"), Some("WMA".into()));
        assert_eq!(label("", "/m/a.xyz"), Some("XYZ".into()));
        assert_eq!(label("pcm_s16le", "/m/a.aif"), Some("AIFF".into()));
        // A codec and a container that do not go together are not served.
        assert_eq!(label("mp3", "/m/a.flac"), Some("FLAC".into()));
        assert_eq!(label("flac", "/m/noext"), Some("FLAC".into()));
    }

    #[test]
    fn navidrome_songs_follow_the_quality_and_convert_what_a_receiver_cannot_play() {
        let q = StreamQuality::Original;
        let plan = |suffix, kbps: u64, q| navidrome(suffix, "", kbps * 1000, q);
        assert_eq!(
            plan("flac", 900, q),
            StreamPlan::Original {
                content_type: "audio/flac"
            }
        );
        assert_eq!(
            plan("m4a", 256, q),
            StreamPlan::Original {
                content_type: "audio/mp4"
            }
        );
        let mp3 = StreamPlan::Convert {
            format: "mp3",
            kbps: 320,
            content_type: "audio/mpeg",
        };
        for (suffix, kbps) in [
            ("m4a", 900),
            ("ape", 700),
            ("wv", 600),
            ("aiff", 1411),
            ("wma", 128),
        ] {
            assert_eq!(plan(suffix, kbps, q), mp3, "{suffix}");
        }
        // Without a bit rate an `.m4a` is converted, unless the scan says AAC.
        assert_eq!(navidrome("m4a", "", 0, q), mp3);
        assert_eq!(navidrome("m4a", "alac", 256_000, q), mp3);
        assert_eq!(
            navidrome("m4a", "aac", 0, q),
            StreamPlan::Original {
                content_type: "audio/mp4"
            }
        );
        assert_eq!(
            plan("MP3", 128, StreamQuality::Mp3128),
            StreamPlan::Original {
                content_type: "audio/mpeg"
            }
        );
        assert!(matches!(
            plan("mp3", 320, StreamQuality::Mp3128),
            StreamPlan::Convert { .. }
        ));
        assert_eq!(
            plan("flac", 900, StreamQuality::Mp3128),
            StreamPlan::Convert {
                format: "mp3",
                kbps: 128,
                content_type: "audio/mpeg"
            }
        );
        assert_eq!(
            plan("ape", 700, StreamQuality::Opus192),
            StreamPlan::Convert {
                format: "opus",
                kbps: 192,
                content_type: "audio/ogg"
            }
        );
    }

    #[test]
    fn a_station_has_the_content_type_of_its_codec_or_address() {
        assert_eq!(station("MP3", "http://s/live"), "audio/mpeg");
        assert_eq!(station("AAC+", "http://s/live"), "audio/aac");
        assert_eq!(station("", "http://s/live.aac?x=1"), "audio/aac");
        assert_eq!(station("", "http://s/live.ogg"), "audio/ogg");
        assert_eq!(
            station("", "https://s/hls/index.m3u8?t=1"),
            "application/x-mpegurl"
        );
        assert_eq!(station("", "http://s/stream"), "audio/mpeg");
    }

    #[test]
    fn audiobookshelf_formats_and_aliases() {
        assert_eq!(
            audiobookshelf("mp3").unwrap(),
            playable("audio/mpeg", "mp3")
        );
        assert_eq!(
            audiobookshelf(".m4b").unwrap(),
            playable("audio/mp4", "m4b")
        );
        assert_eq!(audiobookshelf("mp4").unwrap(), playable("audio/mp4", "m4a"));
        assert_eq!(
            audiobookshelf("vorbis").unwrap(),
            playable("audio/ogg", "ogg")
        );
        assert_eq!(
            audiobookshelf("mpeg").unwrap(),
            playable("audio/mpeg", "mp3")
        );
        assert!(audiobookshelf("alac").is_err());
    }
}
