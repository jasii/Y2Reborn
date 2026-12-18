//! Y2 voice search and signal diagnostics. Never open the FM input as a fallback.
use std::process::{Child, Command, Stdio};

const MIC: &str = ": Y2 Mic Capture ";
const DIGITAL: &str = ": Y2 Digital Check ";

fn device(pcms: &str, name: &str) -> Option<String> {
    let mut found = pcms
        .lines()
        .filter(|line| line.contains(name) && line.ends_with("capture 1"));
    let (card, dev) = found.next()?.split_once(':')?.0.split_once('-')?;
    if found.next().is_some() {
        return None;
    }
    Some(format!(
        "hw:{},{}",
        card.parse::<u8>().ok()?,
        dev.parse::<u8>().ok()?
    ))
}

pub fn input(digital: bool) -> Option<String> {
    if digital && !reborn_core::mic_developer_tools() {
        return None;
    }
    device(
        &std::fs::read_to_string("/proc/asound/pcm").ok()?,
        if digital { DIGITAL } else { MIC },
    )
}

pub fn capture(digital: bool) -> Option<Child> {
    Command::new("/usr/bin/arecord")
        .args([
            "-q",
            "-D",
            &input(digital)?,
            "-t",
            "raw",
            "-d",
            if digital { "2" } else { "5" },
            "-c",
            "2",
            "-r",
            "48000",
            "-f",
            "S16_LE",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn speech_files(ready: impl Fn(&str) -> bool) -> bool {
    [
        "transcribe",
        "encoder_model.ort",
        "decoder_model_merged.ort",
        "tokens.txt",
        "cpu.conf",
        "libonnxruntime.so",
        "libsherpa-onnx-c-api.so",
    ]
    .into_iter()
    .all(ready)
}

pub fn speech_available() -> bool {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &str| {
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    executable("/usr/bin/arecord")
        && executable("/usr/lib/y2-speech/transcribe")
        && speech_files(|name| {
            std::fs::File::open(std::path::Path::new("/usr/lib/y2-speech").join(name)).is_ok()
        })
}

pub fn available_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/meminfo")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Run the optional recognizer in a separate process so leaving the test
/// releases the model and can interrupt a decode at any point.
pub fn recognizer(mode: &str) -> std::io::Result<Child> {
    if mode != "serve"
        && !(reborn_core::mic_developer_tools() && matches!(mode, "quick" | "2" | "4"))
    {
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    const DIR: &str = "/usr/lib/y2-speech";
    Command::new("/usr/lib/y2-speech/transcribe")
        .arg(mode)
        .current_dir(DIR)
        .env("LD_LIBRARY_PATH", DIR)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// During capture the diagnostic kernel compares the active ADC, PMIC
/// and interconnect fields against the programmed route. Zero means match,
/// positive identifies the first mismatched register, negative a read error.
pub fn route_check() -> Option<i32> {
    if !reborn_core::mic_developer_tools() {
        return None;
    }
    let state =
        std::fs::read_to_string("/sys/bus/platform/devices/11220000.audio-controller/state")
            .ok()?;
    state
        .lines()
        .find_map(|line| line.strip_prefix("mic_check="))?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_files_are_independent_of_diagnostics() {
        assert!(speech_files(|_| true));
        for missing in [
            "tokens.txt",
            "transcribe",
            "encoder_model.ort",
            "libonnxruntime.so",
        ] {
            assert!(!speech_files(|name| name != missing));
        }
    }
    #[test]
    fn never_fall_back_to_fm() {
        let fm = "00-02: Y2 FM Capture (*) :  : capture 1\n";
        let mic = "00-03: Y2 Mic Capture (*) :  : capture 1\n";
        let digital = "00-04: Y2 Digital Check (*) :  : capture 1\n";
        let all = format!("{fm}{mic}{digital}");
        assert_eq!(device(&all, DIGITAL).as_deref(), Some("hw:0,4"));
        assert_eq!(device(&all, MIC).as_deref(), Some("hw:0,3"));
        assert_eq!(device(mic, DIGITAL), None);
        assert_eq!(device(fm, MIC), None);
        assert_eq!(
            device(&format!("{fm}{mic}"), MIC).as_deref(),
            Some("hw:0,3")
        );
        assert_eq!(device(&mic.repeat(2), MIC), None);
    }
}
