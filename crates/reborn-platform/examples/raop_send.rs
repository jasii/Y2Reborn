//! Sends a WAV file to an AirPlay 1 (RAOP) receiver: `raop_send <address> <port> <file.wav>
//! [--rsa]`, the file 16-bit stereo PCM at 44.1 kHz. `--rsa` makes the stream encrypted, as a
//! receiver that insists on it gets it.
//!
//! It is the sender the player uses, driven from a file, for trying a receiver (a local
//! shairport-sync in a container, see docs/FORK.md). Build it where the platform crate builds
//! (the Linux check image):
//!
//!     cargo run -p reborn-platform --example raop_send -- 172.17.0.2 5000 tone.wav
use reborn_platform::raop::{self, Support, Target};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// The sample data of a 16-bit stereo 44.1 kHz PCM WAV file.
fn samples(file: &[u8]) -> Result<&[u8], String> {
    if file.len() < 12 || &file[..4] != b"RIFF" || &file[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut at = 12;
    let mut format_ok = false;
    while at + 8 <= file.len() {
        let id = &file[at..at + 4];
        let length = u32::from_le_bytes([file[at + 4], file[at + 5], file[at + 6], file[at + 7]]);
        let body = at + 8;
        let end = (body + length as usize).min(file.len());
        if id == b"fmt " && end - body >= 16 {
            let field = |i: usize| u16::from_le_bytes([file[body + i], file[body + i + 1]]);
            let rate = u32::from_le_bytes([
                file[body + 4],
                file[body + 5],
                file[body + 6],
                file[body + 7],
            ]);
            format_ok = field(0) == 1 && field(2) == 2 && rate == 44_100 && field(14) == 16;
        } else if id == b"data" {
            if !format_ok {
                return Err("the WAV file must be 16-bit stereo PCM at 44100 Hz".into());
            }
            return Ok(&file[body..end]);
        }
        at = body + length as usize + (length as usize & 1);
    }
    Err("the WAV file has no data".into())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: raop_send <address> <port> <file.wav> [--rsa]";
    let address: Ipv4Addr = args.next().ok_or(usage)?.parse()?;
    let port: u16 = args.next().ok_or(usage)?.parse()?;
    let path = args.next().ok_or(usage)?;
    let rsa = args.next().as_deref() == Some("--rsa");
    let file = std::fs::read(&path)?;
    let pcm = samples(&file)?;
    let target = Target {
        address,
        port,
        support: Support {
            clear: !rsa,
            rsa: true,
            password: false,
        },
        volume: 30,
    };
    let stream = raop::connect(&target).map_err(|e| format!("could not connect: {}", e.text()))?;
    println!("connected, receiver latency {} ms", stream.latency_ms());
    let pipe = stream.pipe();
    let started = Instant::now();
    let mut at = 0;
    while at < pcm.len() {
        if let Some(why) = stream.lost() {
            return Err(format!("lost the receiver: {why}").into());
        }
        at += pipe.write(&pcm[at..])? * 4;
    }
    println!(
        "{} frames written in {:?}",
        pcm.len() / 4,
        started.elapsed()
    );
    while pipe.delay() > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Let the receiver play out what it has buffered before the session ends.
    std::thread::sleep(Duration::from_millis(500));
    println!("played in {:?}", started.elapsed());
    stream.close();
    std::thread::sleep(Duration::from_millis(300));
    Ok(())
}
