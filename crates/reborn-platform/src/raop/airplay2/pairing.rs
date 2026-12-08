//! HomeKit pairing as AirPlay 2 uses it, from the sender's side.
//!
//! * Transient pair-setup (`/pair-setup`, M1 to M4): SRP-6a with the fixed code 3939; no keys
//!   are kept and the SRP session key becomes the secret of the control channel.
//! * PIN pair-setup (M1 to M6): the code shown on the receiver; ends with each side holding the
//!   other's Ed25519 key, which is what a [`Pairing`] is.
//! * Pair-verify (M1 to M4): X25519 with both sides proving their Ed25519 identity; its shared
//!   secret becomes the secret of the control channel.
//!
//! The messages are TLV8 ([`super::tlv8`]); the conversation goes through a [`Peer`].

use super::crypto::{self, Curve, Identity};
use super::srp;
use super::tlv8::{kind, Tlv};
use super::Error;
use openssl::hash::MessageDigest;

/// The code of transient pairing.
pub const TRANSIENT_PIN: &str = "3939";

/// The SRP user of pair-setup.
const USER: &str = "Pair-Setup";

/// The pairing method of the first message and the flag of a transient setup.
const METHOD_SETUP: u8 = 0;
const FLAG_TRANSIENT: u8 = 0x10;

/// The `X-Apple-HKP` types: normal pairing and transient pairing.
pub const HKP_NORMAL: &str = "3";
pub const HKP_TRANSIENT: &str = "4";

/// The error codes of a pairing answer.
mod code {
    pub const AUTHENTICATION: u8 = 2;
    pub const BACKOFF: u8 = 3;
    pub const MAX_TRIES: u8 = 5;
    pub const BUSY: u8 = 7;
}

/// Where pairing messages go: the receiver, or a stand-in in tests.
pub trait Peer {
    /// POST `body` to `path` with the `X-Apple-HKP` type `hkp`; the answer's body.
    fn post(&mut self, path: &str, hkp: &str, body: &[u8]) -> Result<Vec<u8>, Error>;
}

/// What a pairing with one receiver leaves: our identity and the receiver's key.
#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    /// Our name in the pairing: a UUID.
    pub identifier: String,
    /// Our Ed25519 private seed.
    pub seed: [u8; 32],
    /// The receiver's Ed25519 public key.
    pub accessory_public: [u8; 32],
    /// The receiver's name in the pairing (its `pi`, a UUID, or its device id).
    pub accessory_id: Vec<u8>,
}

/// The keys are left out: a pairing is never shown in a log or a panic message.
impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairing")
            .field("identifier", &self.identifier)
            .field("seed", &"<redacted>")
            .field("accessory_public", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn text(error: String) -> Error {
    Error::Protocol(error)
}

fn tlv_of(bytes: &[u8]) -> Result<Tlv, Error> {
    Tlv::decode(bytes).ok_or_else(|| Error::Protocol("a damaged pairing message".into()))
}

/// What a state-`want` answer holds, or the error it carries. `setup`: an authentication error
/// then means the code was wrong.
fn expect(bytes: &[u8], want: u8, setup: bool) -> Result<Tlv, Error> {
    let tlv = tlv_of(bytes)?;
    if let Some(&[error]) = tlv.get(kind::ERROR) {
        return Err(match error {
            code::AUTHENTICATION if setup => Error::WrongPin,
            code::AUTHENTICATION => Error::Unpaired,
            code::BACKOFF | code::MAX_TRIES | code::BUSY => Error::Busy,
            _ => Error::PairingRefused,
        });
    }
    match tlv.get(kind::STATE) {
        Some(&[state]) if state == want => Ok(tlv),
        _ => Err(Error::Protocol("the receiver answered out of order".into())),
    }
}

/// SRP up to the receiver's M4: the session key.
fn srp_run(peer: &mut dyn Peer, hkp: &str, pin: &str, first: Tlv) -> Result<Vec<u8>, Error> {
    let m2 = expect(&peer.post("/pair-setup", hkp, &first.encode())?, 2, true)?;
    let salt = m2
        .get(kind::SALT)
        .ok_or_else(|| Error::Protocol("pairing without a salt".into()))?;
    let b_pub = m2
        .get(kind::PUBLIC_KEY)
        .ok_or_else(|| Error::Protocol("pairing without a public key".into()))?;
    let a = crypto::random(32).map_err(text)?;
    let client = srp::Client::new(
        srp::Group::homekit().map_err(text)?,
        MessageDigest::sha512(),
        USER,
        pin,
        &a,
    )
    .map_err(text)?;
    let proof = client.proof(salt, b_pub).map_err(text)?;
    let m3 = Tlv::new()
        .with(kind::STATE, &[3])
        .with(kind::PUBLIC_KEY, &client.public())
        .with(kind::PROOF, &proof.client);
    let m4 = expect(&peer.post("/pair-setup", hkp, &m3.encode())?, 4, true)?;
    // The receiver proves it knew the code too.
    match m4.get(kind::PROOF) {
        Some(server) if server == proof.server.as_slice() => Ok(proof.key),
        Some(_) => Err(Error::WrongPin),
        None => Err(Error::Protocol("the receiver sent no proof".into())),
    }
}

/// Transient pair-setup: the secret of the control channel (the SRP session key).
pub fn setup_transient(peer: &mut dyn Peer) -> Result<Vec<u8>, Error> {
    let first = Tlv::new()
        .with(kind::METHOD, &[METHOD_SETUP])
        .with(kind::STATE, &[1])
        .with(kind::FLAGS, &[FLAG_TRANSIENT]);
    srp_run(peer, HKP_TRANSIENT, TRANSIENT_PIN, first)
}

/// PIN pair-setup with the code shown on the receiver: the pairing to keep.
pub fn setup_pin(peer: &mut dyn Peer, pin: &str) -> Result<Pairing, Error> {
    let first = Tlv::new()
        .with(kind::METHOD, &[METHOD_SETUP])
        .with(kind::STATE, &[1]);
    let key = srp_run(peer, HKP_NORMAL, pin, first)?;
    let identity = Identity::generate().map_err(text)?;
    let identifier = uuid()?;
    let public = identity.public().map_err(text)?;
    let sign_key = crypto::derive_key(
        &key,
        "Pair-Setup-Controller-Sign-Salt",
        "Pair-Setup-Controller-Sign-Info",
    )
    .map_err(text)?;
    let signed = [sign_key.as_slice(), identifier.as_bytes(), &public].concat();
    let inner = Tlv::new()
        .with(kind::IDENTIFIER, identifier.as_bytes())
        .with(kind::PUBLIC_KEY, &public)
        .with(kind::SIGNATURE, &identity.sign(&signed).map_err(text)?);
    let seal_key = crypto::derive_key(&key, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info")
        .map_err(text)?;
    let sealed = crypto::seal(
        &seal_key,
        &crypto::label_nonce(b"PS-Msg05"),
        &[],
        &inner.encode(),
    )
    .map_err(text)?;
    let m5 = Tlv::new()
        .with(kind::STATE, &[5])
        .with(kind::ENCRYPTED_DATA, &sealed);
    let m6 = expect(
        &peer.post("/pair-setup", HKP_NORMAL, &m5.encode())?,
        6,
        true,
    )?;
    let sealed = m6
        .get(kind::ENCRYPTED_DATA)
        .ok_or_else(|| Error::Protocol("pairing without its data".into()))?;
    let plain = crypto::open(&seal_key, &crypto::label_nonce(b"PS-Msg06"), &[], sealed)
        .ok_or_else(|| Error::Protocol("the receiver's pairing data did not open".into()))?;
    let accessory = tlv_of(&plain)?;
    let (Some(id), Some(public_key), Some(signature)) = (
        accessory.get(kind::IDENTIFIER),
        accessory.get(kind::PUBLIC_KEY),
        accessory.get(kind::SIGNATURE),
    ) else {
        return Err(Error::Protocol(
            "the receiver's pairing data was short".into(),
        ));
    };
    let accessory_key = crypto::derive_key(
        &key,
        "Pair-Setup-Accessory-Sign-Salt",
        "Pair-Setup-Accessory-Sign-Info",
    )
    .map_err(text)?;
    let signed = [accessory_key.as_slice(), id, public_key].concat();
    if !crypto::verify(public_key, &signed, signature) {
        return Err(Error::PairingRefused);
    }
    Ok(Pairing {
        identifier,
        seed: identity.seed().map_err(text)?,
        accessory_public: <[u8; 32]>::try_from(public_key)
            .map_err(|_| Error::Protocol("the receiver's key was the wrong size".into()))?,
        accessory_id: id.to_vec(),
    })
}

/// Pair-verify with a kept pairing: the secret of the control channel (X25519).
pub fn verify(peer: &mut dyn Peer, pairing: &Pairing) -> Result<Vec<u8>, Error> {
    let curve = Curve::generate().map_err(text)?;
    let ours = curve.public().map_err(text)?;
    let m1 = Tlv::new()
        .with(kind::STATE, &[1])
        .with(kind::PUBLIC_KEY, &ours);
    let m2 = expect(
        &peer.post("/pair-verify", HKP_NORMAL, &m1.encode())?,
        2,
        false,
    )?;
    let theirs = m2
        .get(kind::PUBLIC_KEY)
        .ok_or_else(|| Error::Protocol("pair-verify without a public key".into()))?;
    let sealed = m2
        .get(kind::ENCRYPTED_DATA)
        .ok_or_else(|| Error::Protocol("pair-verify without its data".into()))?;
    let shared = curve.shared(theirs).map_err(text)?;
    let key = crypto::derive_key(
        &shared,
        "Pair-Verify-Encrypt-Salt",
        "Pair-Verify-Encrypt-Info",
    )
    .map_err(text)?;
    let plain = crypto::open(&key, &crypto::label_nonce(b"PV-Msg02"), &[], sealed)
        .ok_or_else(|| Error::Protocol("the receiver's verify data did not open".into()))?;
    let inner = tlv_of(&plain)?;
    let (Some(id), Some(signature)) = (inner.get(kind::IDENTIFIER), inner.get(kind::SIGNATURE))
    else {
        return Err(Error::Protocol(
            "the receiver's verify data was short".into(),
        ));
    };
    let signed = [theirs, id, ours.as_slice()].concat();
    // A receiver that is not the one paired with (or a changed key) does not verify.
    if id != pairing.accessory_id.as_slice()
        || !crypto::verify(&pairing.accessory_public, &signed, signature)
    {
        return Err(Error::Unpaired);
    }
    let identity = Identity::from_seed(&pairing.seed).map_err(text)?;
    let mine = [ours.as_slice(), pairing.identifier.as_bytes(), theirs].concat();
    let inner = Tlv::new()
        .with(kind::IDENTIFIER, pairing.identifier.as_bytes())
        .with(kind::SIGNATURE, &identity.sign(&mine).map_err(text)?);
    let sealed = crypto::seal(
        &key,
        &crypto::label_nonce(b"PV-Msg03"),
        &[],
        &inner.encode(),
    )
    .map_err(text)?;
    let m3 = Tlv::new()
        .with(kind::STATE, &[3])
        .with(kind::ENCRYPTED_DATA, &sealed);
    expect(
        &peer.post("/pair-verify", HKP_NORMAL, &m3.encode())?,
        4,
        false,
    )?;
    Ok(shared)
}

/// A random UUID (version 4) as text.
pub fn uuid() -> Result<String, Error> {
    let mut bytes = crypto::random_array::<16>().map_err(text)?;
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}
