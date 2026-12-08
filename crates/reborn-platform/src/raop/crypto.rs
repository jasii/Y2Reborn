//! The encryption of a RAOP stream, for receivers that insist on it (TXT `et` without 0).
//!
//! The sender makes a random AES-128 key and IV, sends the key to the receiver in the ANNOUNCE
//! (`a=rsaaeskey`, RSA-OAEP under the AirPort Express public key every RAOP receiver holds the
//! private half of; `a=aesiv`, both base64 without padding) and encrypts each audio payload with
//! AES-128-CBC from the same IV. A packet restarts the chain; only whole 16-byte blocks are
//! encrypted and the last bytes (fewer than 16) go as they are.

use openssl::{
    base64,
    bn::BigNum,
    rand::rand_bytes,
    rsa::{Padding, Rsa},
    symm::{Cipher, Crypter, Mode},
};

/// The modulus of the receivers' public key (2048 bits, exponent 65537), base64.
const APPLE_MODULUS: &str = "59dE8qLieItsH1WgjrcFRKj6eUWqi+bGLOX1HL3U3GhC/j0Qg90u3sG/1CUtwC\
5vOYvfDmFI6oSFXi5ELabWJmT2dKHzBJKa3k9ok+8t9ucRqMd6DZHJ2YCCLlDRKSKv6kDqnw4UwPdpOMXziC/AMj3Z/lU\
VX1G7WSHCAWKf1zNS1eLvqr+boEjXuBOitnZ/bDzPHrTOZz0Dew0uowxf/+sG+NCK3eQJVxqcaJ/vEHKIVd2M+5qL71yJ\
Q+87X6oV3eaYvt3zWZYD6z5vYTcrtij2VZ9Zmni/UAaHqn9JdsBWLUEpVviYnhimNVvYFZeCXg/IdTQ+x4IRdiXNv5hEe\
w==";

const BLOCK: usize = 16;

/// What went wrong with OpenSSL, as a sentence.
fn text(error: impl std::fmt::Display) -> String {
    format!("encryption: {error}")
}

/// `bytes` as base64 without the trailing `=`.
pub fn base64_unpadded(bytes: &[u8]) -> String {
    base64::encode_block(bytes).trim_end_matches('=').to_owned()
}

/// The stream's key and IV.
#[derive(Clone)]
pub struct StreamKey {
    key: [u8; BLOCK],
    iv: [u8; BLOCK],
}

impl StreamKey {
    pub fn random() -> Result<StreamKey, String> {
        let mut key = [0; BLOCK];
        let mut iv = [0; BLOCK];
        rand_bytes(&mut key).map_err(text)?;
        rand_bytes(&mut iv).map_err(text)?;
        Ok(StreamKey { key, iv })
    }

    /// For tests that know the key.
    #[cfg(test)]
    pub fn of(key: [u8; BLOCK], iv: [u8; BLOCK]) -> StreamKey {
        StreamKey { key, iv }
    }

    /// The IV as the ANNOUNCE carries it.
    pub fn iv_text(&self) -> String {
        base64_unpadded(&self.iv)
    }

    /// The key wrapped for the receiver, as the ANNOUNCE carries it.
    pub fn wrapped(&self) -> Result<String, String> {
        let modulus = BigNum::from_slice(&base64::decode_block(APPLE_MODULUS).map_err(text)?)
            .map_err(text)?;
        let exponent = BigNum::from_u32(65_537).map_err(text)?;
        let public = Rsa::from_public_components(modulus, exponent).map_err(text)?;
        self.wrapped_with(&public)
    }

    /// The key wrapped under `public` (RSA-OAEP, SHA-1).
    pub fn wrapped_with(&self, public: &Rsa<openssl::pkey::Public>) -> Result<String, String> {
        let mut out = vec![0; public.size() as usize];
        let length = public
            .public_encrypt(&self.key, &mut out, Padding::PKCS1_OAEP)
            .map_err(text)?;
        out.truncate(length);
        Ok(base64_unpadded(&out))
    }

    /// An audio payload as it goes on the wire.
    pub fn seal(&self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let whole = payload.len() - payload.len() % BLOCK;
        let mut crypter = Crypter::new(
            Cipher::aes_128_cbc(),
            Mode::Encrypt,
            &self.key,
            Some(&self.iv),
        )
        .map_err(text)?;
        crypter.pad(false);
        let mut out = vec![0; whole + BLOCK];
        let mut length = crypter.update(&payload[..whole], &mut out).map_err(text)?;
        length += crypter.finalize(&mut out[length..]).map_err(text)?;
        out.truncate(length);
        out.extend_from_slice(&payload[whole..]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> StreamKey {
        StreamKey::of(
            *b"0123456789abcdef",
            [7, 6, 5, 4, 3, 2, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        )
    }

    #[test]
    fn a_payload_round_trips_and_its_tail_stays_clear() {
        let k = key();
        let payload: Vec<u8> = (0..1_412u32).map(|i| (i * 7) as u8).collect();
        let sealed = k.seal(&payload).unwrap_or_default();
        assert_eq!(sealed.len(), payload.len());
        let whole = payload.len() - payload.len() % BLOCK;
        assert_ne!(sealed[..whole], payload[..whole]);
        assert_eq!(sealed[whole..], payload[whole..]);
        let mut crypter =
            Crypter::new(Cipher::aes_128_cbc(), Mode::Decrypt, &k.key, Some(&k.iv)).unwrap();
        crypter.pad(false);
        let mut out = vec![0; whole + BLOCK];
        let mut n = crypter.update(&sealed[..whole], &mut out).unwrap();
        n += crypter.finalize(&mut out[n..]).unwrap();
        assert_eq!(out[..n], payload[..whole]);
    }

    #[test]
    fn every_packet_restarts_the_chain() {
        let k = key();
        let payload = [5u8; 64];
        assert_eq!(k.seal(&payload), k.seal(&payload));
        assert_eq!(k.seal(&[1; 10]).unwrap_or_default(), vec![1; 10]);
    }

    #[test]
    fn the_key_is_wrapped_so_only_the_private_half_reads_it() {
        let k = key();
        let private = Rsa::generate(2048).unwrap();
        let public = Rsa::from_public_components(
            private.n().to_owned().unwrap(),
            private.e().to_owned().unwrap(),
        )
        .unwrap();
        let wrapped = k.wrapped_with(&public).unwrap_or_default();
        assert!(!wrapped.contains('='));
        // Base64 of 256 bytes without padding is 342 characters.
        assert_eq!(wrapped.len(), 342);
        let bytes = base64::decode_block(&format!("{wrapped}==")).unwrap();
        let mut out = vec![0; private.size() as usize];
        let n = private
            .private_decrypt(&bytes, &mut out, Padding::PKCS1_OAEP)
            .unwrap();
        assert_eq!(out[..n], k.key);
    }

    #[test]
    fn the_receivers_public_key_takes_a_key_and_the_iv_has_no_padding() {
        let k = key();
        let wrapped = k.wrapped().unwrap_or_default();
        assert_eq!(wrapped.len(), 342);
        assert_eq!(k.iv_text(), "BwYFBAMCAQABAgMEBQYHCA");
        assert!(StreamKey::random().is_ok());
    }
}
