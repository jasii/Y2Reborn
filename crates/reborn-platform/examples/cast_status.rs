//! Asks a Chromecast what it is doing and prints its RECEIVER_STATUS, nothing else:
//! `cast_status <address> [port]` (port 8009 by default).
//!
//! It connects, sends CONNECT and GET_STATUS and reads until the status arrives. It never
//! launches an app, loads media or changes the volume. Build it where the platform crate
//! builds (the Linux check image):
//!
//!     cargo run -p reborn-platform --example cast_status -- 10.10.10.123
use reborn_platform::chromecast::connection::Connection;
use reborn_platform::chromecast::messages as msg;
use reborn_platform::chromecast::proto::{CastMessage, Payload};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let address: IpAddr = args
        .next()
        .ok_or("usage: cast_status <address> [port]")?
        .parse()?;
    let port: u16 = args.next().map_or(Ok(8009), |text| text.parse())?;
    let mut connection = Connection::open(SocketAddr::new(address, port), None)
        .map_err(|e| format!("could not connect: {}", e.text()))?;
    let to = msg::RECEIVER;
    let ask =
        |payload: String, namespace: &str| CastMessage::text(msg::SENDER, to, namespace, payload);
    connection
        .send(&ask(msg::connect(), msg::NS_CONNECTION))
        .map_err(|e| e.text())?;
    connection
        .send(&ask(msg::get_status(1), msg::NS_RECEIVER))
        .map_err(|e| e.text())?;
    let end = Instant::now() + Duration::from_secs(6);
    while Instant::now() < end {
        let Some(message) = connection
            .receive(Duration::from_millis(200))
            .map_err(|e| e.text())?
        else {
            continue;
        };
        let Payload::Text(text) = message.payload else {
            continue;
        };
        if msg::header(&text).kind == "RECEIVER_STATUS" {
            println!("{text}");
            let status = msg::receiver_status(&text);
            let apps: Vec<String> = status
                .applications
                .iter()
                .map(|a| format!("{} (session {})", a.app_id, a.session_id))
                .collect();
            println!(
                "apps: {}",
                if apps.is_empty() {
                    "none".into()
                } else {
                    apps.join(", ")
                }
            );
            if let Some(level) = status.volume.and_then(|v| v.level) {
                println!("volume: {level:.2}");
            }
            connection.close();
            return Ok(());
        }
    }
    Err("no status came within 6 seconds".into())
}
