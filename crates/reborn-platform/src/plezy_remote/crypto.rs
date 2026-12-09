//! Plezy Remote key derivation, beacon/handshake tags and frame encryption, byte for byte as
//! Plezy's `RemoteAuthService` (`lib/services/companion_remote/remote_auth_service.dart`).

use super::Error;
use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::sign::Signer;
use openssl::symm::{self, Cipher};

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 32;
const TAG_LEN: usize = 16;
pub type Key = [u8; KEY_LEN];

/// HKDF salt of the long-term secrets.
const SALT: &[u8] = b"plezy-remote-v1";
/// Seconds per discovery-tag window.
const TAG_WINDOW_SECONDS: u64 = 300;
/// GCM nonce direction of frames the host sends.
pub const DIRECTION_HOST: u32 = 1;
/// GCM nonce direction of frames the remote (this player) sends.
pub const DIRECTION_CLIENT: u32 = 2;

fn crypto_error(e: openssl::error::ErrorStack) -> Error {
    Error::Crypto(e.to_string())
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> Result<Key, Error> {
    let pkey = PKey::hmac(key).map_err(crypto_error)?;
    let mut signer = Signer::new(MessageDigest::sha256(), &pkey).map_err(crypto_error)?;
    for part in parts {
        signer.update(part).map_err(crypto_error)?;
    }
    let mac = signer.sign_to_vec().map_err(crypto_error)?;
    let mut out = [0u8; KEY_LEN];
    if mac.len() != KEY_LEN {
        return Err(Error::Crypto("HMAC-SHA256 length".into()));
    }
    out.copy_from_slice(&mac);
    Ok(out)
}

/// RFC 5869 HKDF-SHA256 with a 32-byte output (one expand block), as Plezy's
/// `Hkdf(hmac: Hmac(Sha256()), outputLength: 32)`. An empty salt is HashLen zero bytes, which
/// is the same HMAC key as Dart's empty one.
pub fn hkdf32(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<Key, Error> {
    let zeros = [0u8; KEY_LEN];
    let salt = if salt.is_empty() { &zeros[..] } else { salt };
    let prk = hmac_sha256(salt, &[ikm])?;
    hmac_sha256(&prk, &[info, &[1u8]])
}

/// `[4-byte big-endian length][bytes]`, Plezy's `_writeLengthPrefixed`.
fn push_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Plex Home secret: IKM is the home id (decimal) and the lower-cased admin UUID.
pub fn plex_home_secret(home_id: u64, admin_uuid: &str) -> Result<Key, Error> {
    let mut ikm = Vec::new();
    push_prefixed(&mut ikm, home_id.to_string().as_bytes());
    push_prefixed(&mut ikm, admin_uuid.to_lowercase().as_bytes());
    hkdf32(&ikm, SALT, b"home-secret")
}

/// Jellyfin/Emby secret: IKM is the lower-cased server id and user id.
pub fn jellyfin_secret(server_id: &str, user_id: &str) -> Result<Key, Error> {
    let mut ikm = Vec::new();
    push_prefixed(&mut ikm, server_id.to_lowercase().as_bytes());
    push_prefixed(&mut ikm, user_id.to_lowercase().as_bytes());
    hkdf32(&ikm, SALT, b"jellyfin-secret")
}

pub fn discovery_key(home_secret: &Key) -> Result<Key, Error> {
    hkdf32(home_secret, &[], b"discovery")
}

/// `v1.` + unpadded base64url of the first 16 bytes of HMAC(home secret, "auth-context-id").
pub fn auth_context_id(home_secret: &Key) -> Result<String, Error> {
    let mac = hmac_sha256(home_secret, &[b"auth-context-id"])?;
    let b64 = openssl::base64::encode_block(&mac[..16]);
    let url: String = b64
        .chars()
        .filter(|c| *c != '=')
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    Ok(format!("v1.{url}"))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The beacon's rotating `homeHash` for one 5-minute window.
pub fn discovery_tag(discovery_key: &Key, window: u64) -> Result<String, Error> {
    let msg = format!("identify|{window}");
    Ok(hex(&hmac_sha256(discovery_key, &[msg.as_bytes()])?))
}

/// True when `tag` is the tag of the window of `now_secs` or either neighbour.
pub fn matches_discovery_tag(tag: &str, discovery_key: &Key, now_secs: u64) -> bool {
    let window = now_secs / TAG_WINDOW_SECONDS;
    [window.saturating_sub(1), window, window + 1]
        .iter()
        .any(|w| discovery_tag(discovery_key, *w).is_ok_and(|t| constant_time_eq(&t, tag)))
}

/// The signed fields of a beacon, in Plezy's canonical order.
pub struct BeaconFields<'a> {
    pub version: i64,
    pub home_hash: &'a str,
    pub name: &'a str,
    pub platform: &'a str,
    pub client_id: &'a str,
    pub port: i64,
    pub ips: &'a [String],
}

pub fn beacon_hmac(discovery_key: &Key, b: &BeaconFields<'_>) -> Result<String, Error> {
    let mut sorted = b.ips.to_vec();
    sorted.sort();
    let mut msg = Vec::new();
    push_prefixed(&mut msg, b.version.to_string().as_bytes());
    push_prefixed(&mut msg, b.home_hash.as_bytes());
    push_prefixed(&mut msg, b.name.as_bytes());
    push_prefixed(&mut msg, b.platform.as_bytes());
    push_prefixed(&mut msg, b.client_id.as_bytes());
    push_prefixed(&mut msg, b.port.to_string().as_bytes());
    push_prefixed(&mut msg, sorted.join(",").as_bytes());
    Ok(hex(&hmac_sha256(discovery_key, &[&msg])?))
}

/// What the auth tag covers: both nonces and every identity string of the `auth` message.
pub struct Transcript<'a> {
    pub host_nonce: &'a [u8],
    pub client_nonce: &'a [u8],
    pub host_client_id: &'a str,
    pub user_uuid: &'a str,
    pub client_identifier: &'a str,
    pub device_name: &'a str,
    pub platform: &'a str,
}

/// Hex HMAC-SHA256 under the home secret of `"plezy-auth-v1|" || nonces || prefixed strings`.
pub fn auth_tag(home_secret: &Key, t: &Transcript<'_>) -> Result<String, Error> {
    let mut msg = b"plezy-auth-v1|".to_vec();
    msg.extend_from_slice(t.host_nonce);
    msg.extend_from_slice(t.client_nonce);
    for field in [
        t.host_client_id,
        t.user_uuid,
        t.client_identifier,
        t.device_name,
        t.platform,
    ] {
        push_prefixed(&mut msg, field.as_bytes());
    }
    Ok(hex(&hmac_sha256(home_secret, &[&msg])?))
}

/// Per-connection AES-256-GCM key: HKDF(home, salt = host‖client nonce, "plezy-session-v1"),
/// then HKDF(that, no salt, "encryption").
pub fn session_key(
    home_secret: &Key,
    host_nonce: &[u8],
    client_nonce: &[u8],
) -> Result<Key, Error> {
    let mut salt = host_nonce.to_vec();
    salt.extend_from_slice(client_nonce);
    let session = hkdf32(home_secret, &salt, b"plezy-session-v1")?;
    hkdf32(&session, &[], b"encryption")
}

/// 12-byte GCM nonce: 4-byte big-endian direction, 8-byte big-endian message counter.
pub fn frame_nonce(direction: u32, counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..4].copy_from_slice(&direction.to_be_bytes());
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// `ciphertext ‖ 16-byte tag`, no AAD (the nonce is implicit from the counters).
pub fn seal(key: &Key, nonce: &[u8; 12], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    let mut tag = [0u8; TAG_LEN];
    let mut out = symm::encrypt_aead(
        Cipher::aes_256_gcm(),
        key,
        Some(nonce),
        &[],
        plaintext,
        &mut tag,
    )
    .map_err(crypto_error)?;
    out.extend_from_slice(&tag);
    Ok(out)
}

pub fn open(key: &Key, nonce: &[u8; 12], data: &[u8]) -> Result<Vec<u8>, Error> {
    if data.len() < TAG_LEN {
        return Err(Error::Protocol("encrypted frame too short".into()));
    }
    let (body, tag) = data.split_at(data.len() - TAG_LEN);
    symm::decrypt_aead(Cipher::aes_256_gcm(), key, Some(nonce), &[], body, tag)
        .map_err(|_| Error::Protocol("frame did not decrypt".into()))
}

pub fn random_nonce() -> Result<[u8; NONCE_LEN], Error> {
    let mut out = [0u8; NONCE_LEN];
    openssl::rand::rand_bytes(&mut out).map_err(crypto_error)?;
    Ok(out)
}

/// Comparison whose time does not depend on where the strings differ.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[cfg(test)]
#[path = "crypto_tests.rs"]
mod tests;
