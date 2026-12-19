//! AirPlay 2 sender, for receivers that speak it (HomePod, Apple TV, AirPlay 2 speakers and TVs).
//!
//! The stream is the one [`super`] makes for AirPlay 1: 352-frame packets of verbatim Apple
//! Lossless, paced against the receiver's buffer, kept for resend requests. What differs is how
//! the session is made and protected:
//!
//! * the RTSP connection goes to the `_airplay._tcp` port and starts with `GET /info`, a binary
//!   property list ([`bplist`]) of what the receiver can do;
//! * it is paired ([`pairing`], messages in [`tlv8`] with SRP-6a in [`srp`]): transiently with the
//!   fixed code 3939 where the receiver allows it, or with the code on its screen, which leaves
//!   a keypair that [`store`] keeps for the next sessions; each session then starts with
//!   pair-verify, and what it agrees encrypts the rest of the RTSP conversation ([`channel`]);
//! * `SETUP` (twice, a property list each) names the timing: NTP (our timing port answers) if the
//!   receiver takes it, else PTP, where we are the master clock ([`ptp`]); and the stream, whose
//!   packets are each sealed with ChaCha20-Poly1305 under a key we give in the `SETUP`
//!   ([`crypto::seal_audio`]);
//! * the connection is kept alive with `POST /feedback` every two seconds.
//!
//! [`session`] has the conversation. `examples/airplay2_send.rs` sends a WAV file.

use std::io;

pub mod bplist;
pub mod channel;
pub mod crypto;
pub mod pairing;
pub mod ptp;
pub mod session;
pub mod srp;
pub mod store;
pub mod tlv8;

#[cfg(test)]
mod fake_accessory_tests;

pub use pairing::Pairing;
pub use session::{connect, query, PinSession, Target};
pub use store::Store;

/// Why a session could not be made, or ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The network: no connection, a socket, a broken conversation.
    Io(String),
    /// The receiver wants the code on its screen and we have no pairing with it.
    PinNeeded,
    /// The code entered was not the one shown.
    WrongPin,
    /// The receiver does not know us (any more): pair again.
    Unpaired,
    /// The receiver is busy, or has had too many tries and asks to wait.
    Busy,
    /// The receiver refused to pair.
    PairingRefused,
    /// The receiver's clock cannot be used here (NTP refused and no PTP).
    TimingUnsupported(String),
    /// The receiver wants something this sender does not do.
    Unsupported(String),
    /// The receiver refused a request.
    Refused { method: String, status: u16 },
    /// The receiver's answer did not make sense.
    Protocol(String),
}

impl Error {
    /// A sentence for the screen or the log.
    pub fn text(&self) -> String {
        match self {
            Error::Io(why) => format!("network error: {why}"),
            Error::PinNeeded => "Enter the code shown on the device".into(),
            Error::WrongPin => "Wrong code. Try again.".into(),
            Error::Unpaired => "The device does not know this player. Pair again.".into(),
            Error::Busy => "The device is busy. Try again in a minute.".into(),
            Error::PairingRefused => "The device refused to pair.".into(),
            Error::TimingUnsupported(why) => format!("The device's clock is not supported: {why}"),
            Error::Unsupported(what) => what.clone(),
            Error::Refused { method, status } => format!("{method} refused ({status})"),
            Error::Protocol(why) => why.clone(),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Io(error.to_string())
    }
}

/// What `GET /info` says of a receiver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Info {
    /// The feature flags, the two words of the `features` TXT record as one number.
    pub features: u64,
    /// The status flags (`statusFlags`).
    pub status: u64,
    pub device_id: String,
    pub name: String,
    pub model: String,
    /// The receiver's pairing identity (`pi`).
    pub pairing_id: String,
}

/// The feature bits this sender looks at.
pub mod feature {
    /// Pairing with a code and keys kept (HomeKit).
    pub const HOMEKIT_PAIRING: u32 = 46;
    /// Pairing without a code (transient).
    pub const TRANSIENT_PAIRING: u32 = 48;
    /// Realtime audio on PTP timing.
    pub const PTP_CLOCK: u32 = 41;
}

impl Info {
    pub fn from_plist(plist: &bplist::Value) -> Info {
        let text = |key: &str| {
            plist
                .get(key)
                .and_then(bplist::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let number = |key: &str| {
            plist
                .get(key)
                .and_then(bplist::Value::as_int)
                .map_or(0, |n| n as u64)
        };
        Info {
            features: match (number("features"), plist.get("fex")) {
                (0, Some(value)) => value.as_data().map_or_else(
                    || crate::cast_discovery::extended_features(&text("fex")),
                    crate::cast_discovery::feature_bytes,
                ),
                (flags, _) => flags,
            },
            status: number("statusFlags"),
            device_id: text("deviceID"),
            name: text("name"),
            model: text("model"),
            pairing_id: text("pi"),
        }
    }

    pub fn has(&self, bit: u32) -> bool {
        self.features >> bit & 1 == 1
    }

    /// The receiver pairs without a code.
    pub fn transient(&self) -> bool {
        self.has(feature::TRANSIENT_PAIRING)
    }

    /// One line for a log or a tool.
    pub fn summary(&self) -> String {
        format!(
            "{} ({}), device {}, features {:#x}, status {:#x}, transient pairing {}, \
             HomeKit pairing {}, PTP {}",
            self.name,
            self.model,
            self.device_id,
            self.features,
            self.status,
            self.transient(),
            self.has(feature::HOMEKIT_PAIRING),
            self.has(feature::PTP_CLOCK)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bplist::Value;

    #[test]
    fn the_info_of_a_receiver_is_read_from_its_plist() {
        let plist = Value::dict(vec![
            ("features", Value::Int(1 << 48 | 1 << 41 | 0x5a7ffff7)),
            ("statusFlags", Value::Int(4)),
            ("deviceID", Value::text("AA:BB:CC:DD:EE:FF")),
            ("name", Value::text("Kitchen")),
            ("model", Value::text("AudioAccessory5,1")),
            ("pi", Value::text("b1c2")),
        ]);
        let info = Info::from_plist(&plist);
        assert_eq!(info.name, "Kitchen");
        assert!(info.transient() && info.has(feature::PTP_CLOCK));
        assert!(!info.has(feature::HOMEKIT_PAIRING));
        assert!(info.summary().contains("transient pairing true"));
        assert_eq!(Info::from_plist(&Value::Bool(true)), Info::default());
    }

    #[test]
    fn errors_have_text_for_the_screen() {
        assert_eq!(Error::WrongPin.text(), "Wrong code. Try again.");
        assert!(Error::Busy.text().contains("busy"));
        assert!(Error::TimingUnsupported("x".into())
            .text()
            .contains("clock"));
    }
}
