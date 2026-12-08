//! The primitives of AirPlay 2 pairing and streaming, all from OpenSSL: HKDF over HMAC, the
//! ChaCha20-Poly1305 AEAD with its nonces, X25519 and Ed25519.

use openssl::{
    derive::Deriver,
    hash::MessageDigest,
    pkey::{Id, PKey, Private, Public},
    rand::rand_bytes,
    sign::{Signer, Verifier},
    symm::{decrypt_aead, encrypt_aead, Cipher},
};

/// What went wrong with OpenSSL, as a sentence.
fn text(error: impl std::fmt::Display) -> String {
    format!("encryption: {error}")
}

pub const TAG: usize = 16;

/// `len` random bytes.
pub fn random(len: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; len];
    rand_bytes(&mut bytes).map_err(text)?;
    Ok(bytes)
}

pub fn random_array<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    rand_bytes(&mut bytes).map_err(text)?;
    Ok(bytes)
}

/// HMAC of `data` under `key`.
pub fn hmac(digest: MessageDigest, key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let key = PKey::hmac(key).map_err(text)?;
    let mut signer = Signer::new(digest, &key).map_err(text)?;
    signer.update(data).map_err(text)?;
    signer.sign_to_vec().map_err(text)
}

/// HKDF (RFC 5869) of `secret`: `len` bytes (at most 255 digests long).
pub fn hkdf(
    digest: MessageDigest,
    secret: &[u8],
    salt: &[u8],
    info: &[u8],
    len: usize,
) -> Result<Vec<u8>, String> {
    // No salt is a salt of as many zero bytes as the digest is long.
    let zeros = vec![0u8; digest.size()];
    let salt = if salt.is_empty() { &zeros } else { salt };
    let extracted = hmac(digest, salt, secret)?;
    let mut out = Vec::with_capacity(len);
    let mut block: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < len {
        let mut input = block.clone();
        input.extend_from_slice(info);
        input.push(counter);
        block = hmac(digest, &extracted, &input)?;
        out.extend_from_slice(&block);
        counter = counter.checked_add(1).ok_or("HKDF output too long")?;
    }
    out.truncate(len);
    Ok(out)
}

/// A 32-byte key from HKDF-SHA512 with the strings HomeKit names its keys by.
pub fn derive_key(secret: &[u8], salt: &str, info: &str) -> Result<[u8; 32], String> {
    let bytes = hkdf(
        MessageDigest::sha512(),
        secret,
        salt.as_bytes(),
        info.as_bytes(),
        32,
    )?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Ok(key)
}

/// The 12-byte nonce of a counter: four zero bytes and the counter little endian.
pub fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// The 12-byte nonce HomeKit pairing names by a label such as `PV-Msg02` (4 zero bytes first).
pub fn label_nonce(label: &[u8; 8]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(label);
    nonce
}

/// `data` encrypted: the ciphertext and then the 16-byte tag.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let mut tag = [0u8; TAG];
    let mut out = encrypt_aead(
        Cipher::chacha20_poly1305(),
        key,
        Some(nonce),
        aad,
        data,
        &mut tag,
    )
    .map_err(text)?;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// What `seal` made, opened; `None` when it does not authenticate.
pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    let split = sealed.len().checked_sub(TAG)?;
    let (data, tag) = sealed.split_at(split);
    decrypt_aead(
        Cipher::chacha20_poly1305(),
        key,
        Some(nonce),
        aad,
        data,
        tag,
    )
    .ok()
}

/// What follows the 12-byte RTP `header` in an AirPlay 2 audio packet: `frame` sealed with the
/// header's bytes 4 to 12 (timestamp and SSRC) as the associated data, then the 8 bytes of the
/// nonce (the other four are zero), which here count the packets.
pub fn seal_audio(
    key: &[u8; 32],
    counter: u64,
    header: &[u8],
    frame: &[u8],
) -> Result<Vec<u8>, String> {
    let aad = header.get(4..12).ok_or("an RTP header of the wrong size")?;
    let mut out = seal(key, &counter_nonce(counter), aad, frame)?;
    out.extend_from_slice(&counter.to_le_bytes());
    Ok(out)
}

/// The frame inside an AirPlay 2 audio `packet` (header, sealed frame, tag, nonce).
pub fn open_audio(key: &[u8; 32], packet: &[u8]) -> Option<Vec<u8>> {
    let split = packet.len().checked_sub(8)?;
    let (body, tail) = packet.split_at(split);
    let (header, sealed) = body.split_at_checked(12)?;
    let mut nonce = [0u8; 12];
    nonce[4..].copy_from_slice(tail);
    open(key, &nonce, header.get(4..12)?, sealed)
}

/// An X25519 key pair.
pub struct Curve {
    key: PKey<Private>,
}

impl Curve {
    pub fn generate() -> Result<Curve, String> {
        PKey::generate_x25519()
            .map(|key| Curve { key })
            .map_err(text)
    }

    pub fn public(&self) -> Result<[u8; 32], String> {
        raw_array(&self.key.raw_public_key().map_err(text)?)
    }

    /// The shared secret with the peer's public key.
    pub fn shared(&self, peer: &[u8]) -> Result<Vec<u8>, String> {
        let peer = PKey::public_key_from_raw_bytes(peer, Id::X25519).map_err(text)?;
        let mut deriver = Deriver::new(&self.key).map_err(text)?;
        deriver.set_peer(&peer).map_err(text)?;
        deriver.derive_to_vec().map_err(text)
    }
}

fn raw_array(bytes: &[u8]) -> Result<[u8; 32], String> {
    <[u8; 32]>::try_from(bytes).map_err(|_| "a key of the wrong size".to_owned())
}

/// An Ed25519 key pair: the long-term identity of a pairing.
pub struct Identity {
    key: PKey<Private>,
}

impl Identity {
    pub fn generate() -> Result<Identity, String> {
        PKey::generate_ed25519()
            .map(|key| Identity { key })
            .map_err(text)
    }

    pub fn from_seed(seed: &[u8; 32]) -> Result<Identity, String> {
        PKey::private_key_from_raw_bytes(seed, Id::ED25519)
            .map(|key| Identity { key })
            .map_err(text)
    }

    pub fn seed(&self) -> Result<[u8; 32], String> {
        raw_array(&self.key.raw_private_key().map_err(text)?)
    }

    pub fn public(&self) -> Result<[u8; 32], String> {
        raw_array(&self.key.raw_public_key().map_err(text)?)
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        let mut signer = Signer::new_without_digest(&self.key).map_err(text)?;
        signer.sign_oneshot_to_vec(message).map_err(text)
    }
}

/// Whether `signature` is `public`'s signature of `message`.
pub fn verify(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let check = || -> Result<bool, openssl::error::ErrorStack> {
        let key: PKey<Public> = PKey::public_key_from_raw_bytes(public, Id::ED25519)?;
        let mut verifier = Verifier::new_without_digest(&key)?;
        verifier.verify_oneshot(signature, message)
    };
    check().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn hkdf_matches_rfc_5869_test_case_1() {
        let okm = hkdf(
            MessageDigest::sha256(),
            &unhex("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
            &unhex("000102030405060708090a0b0c"),
            &unhex("f0f1f2f3f4f5f6f7f8f9"),
            42,
        )
        .unwrap();
        assert_eq!(
            okm,
            unhex(
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf\
                 34007208d5b887185865"
            )
        );
    }

    #[test]
    fn hkdf_matches_rfc_5869_test_case_3_with_no_salt_and_no_info() {
        let okm = hkdf(MessageDigest::sha256(), &[0x0b; 22], &[], &[], 42).unwrap();
        assert_eq!(
            okm,
            unhex(
                "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d\
                 9d201395faa4b61a96c8"
            )
        );
    }

    #[test]
    fn the_aead_matches_rfc_8439_section_2_8_2() {
        let key: [u8; 32] =
            unhex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
                .try_into()
                .unwrap();
        let nonce: [u8; 12] = unhex("070000004041424344454647").try_into().unwrap();
        let aad = unhex("50515253c0c1c2c3c4c5c6c7");
        let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you only one \
                      tip for the future, sunscreen would be it.";
        let sealed = seal(&key, &nonce, &aad, plain).unwrap();
        assert_eq!(&sealed[..8], &unhex("d31a8d34648e60db"));
        assert_eq!(
            &sealed[sealed.len() - TAG..],
            &unhex("1ae10b594f09e26a7e902ecbd0600691")
        );
        assert_eq!(
            open(&key, &nonce, &aad, &sealed).as_deref(),
            Some(&plain[..])
        );
    }

    #[test]
    fn a_changed_byte_or_aad_does_not_open() {
        let key = [9u8; 32];
        let nonce = counter_nonce(3);
        let mut sealed = seal(&key, &nonce, b"aad", b"hello").unwrap();
        assert!(open(&key, &nonce, b"other", &sealed).is_none());
        assert!(open(&key, &counter_nonce(4), b"aad", &sealed).is_none());
        sealed[0] ^= 1;
        assert!(open(&key, &nonce, b"aad", &sealed).is_none());
        assert!(open(&key, &nonce, b"aad", &[0; 3]).is_none());
    }

    #[test]
    fn nonces_have_four_zero_bytes_first() {
        assert_eq!(counter_nonce(1), [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&label_nonce(b"PV-Msg02")[..4], &[0; 4]);
        assert_eq!(&label_nonce(b"PV-Msg02")[4..], b"PV-Msg02");
    }

    #[test]
    fn x25519_agrees_and_matches_rfc_7748() {
        let a = Curve::generate().unwrap();
        let b = Curve::generate().unwrap();
        assert_eq!(
            a.shared(&b.public().unwrap()).unwrap(),
            b.shared(&a.public().unwrap()).unwrap()
        );
        // RFC 7748 section 6.1: Alice's private key and Bob's public key.
        let alice = Curve {
            key: PKey::private_key_from_raw_bytes(
                &unhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a"),
                Id::X25519,
            )
            .unwrap(),
        };
        let shared = alice
            .shared(&unhex(
                "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f",
            ))
            .unwrap();
        assert_eq!(
            shared,
            unhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
        );
    }

    #[test]
    fn ed25519_signs_and_verifies_and_matches_rfc_8032() {
        // RFC 8032 section 7.1 test 1: the empty message.
        let identity = Identity::from_seed(
            &unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .try_into()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            identity.public().unwrap().to_vec(),
            unhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
        );
        let signature = identity.sign(b"").unwrap();
        assert_eq!(
            signature,
            unhex(
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
                 5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
            )
        );
        let public = identity.public().unwrap();
        assert!(verify(&public, b"", &signature));
        assert!(!verify(&public, b"x", &signature));
        assert!(!verify(&[0; 5], b"", &signature));
    }
}
