//! Lists the Chromecasts and AirPlay receivers on the network the computer is on:
//! `cast_scan [seconds] [address]` (8 seconds and the address of the default route by default).
//!
//! The mDNS code is `src/cast_discovery.rs`, which uses `std` only. It is included here
//! instead of linked, so this builds on a Mac, where the platform crate (D-Bus) does not:
//!
//!     rustc --edition 2021 -O crates/reborn-platform/examples/cast_scan.rs -o cast-scan
//!
//! On the player the same module runs inside Reborn (`app/reborn/src/cast.rs`).
#[path = "../src/cast_discovery.rs"]
mod cast_discovery;

use cast_discovery::{Scanner, GROUP, PORT};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::time::{Duration, Instant};

/// The address a packet to the multicast group leaves from.
fn address_toward_group() -> Result<Ipv4Addr, Box<dyn std::error::Error>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((GROUP, PORT))?;
    match socket.local_addr()?.ip() {
        IpAddr::V4(address) => Ok(address),
        IpAddr::V6(_) => Err("no IPv4 address".into()),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let seconds: u64 = args.next().map_or(Ok(8), |text| text.parse())?;
    let bind = match args.next() {
        Some(text) => text.parse()?,
        None => address_toward_group()?,
    };
    println!("scanning from {bind} for {seconds} s");
    let start = Instant::now();
    let mut scanner = Scanner::open(bind, start)?;
    let end = start + Duration::from_secs(seconds);
    while Instant::now() < end {
        scanner.step(Instant::now(), Duration::from_millis(100))?;
    }
    let devices = scanner.directory().devices();
    println!("{} device(s)", devices.len());
    for device in devices {
        if device.airplay_video.is_some() {
            let hints = device.video_hints();
            println!(
                "Paired {} flags {:#x} ID {:?} endpoint {:?} Apple TV {} queue {:?}",
                device.paired_video(),
                hints.features,
                hints.device_id,
                device.video_endpoint(),
                hints.apple_tv,
                hints.prefer_queue
            );
            println!(
                "Photo defaults {:?}, JPEG confirmed {}",
                hints.photo_mode, hints.native_confirmed
            );
        }
        let raop = device
            .raop_port
            .map_or(String::new(), |port| format!(" raop-port {port}"));
        println!(
            "{:?}\t{}\t{}:{}{}\tid {}\tvideo {}\tphotos {}",
            device.kind,
            device.name,
            device.address,
            device.port,
            raop,
            device.id,
            device.can_show_video(),
            device.can_show_photo()
        );
        for (key, value) in &device.txt {
            println!("\t\t{key}={value}");
        }
    }
    Ok(())
}
