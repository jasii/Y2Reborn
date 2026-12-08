//! TLV8, the encoding of HomeKit pairing messages: a run of items, each a 1-byte type, a 1-byte
//! length and that many bytes. A value longer than 255 bytes is split in fragments of the same
//! type that follow each other; two values of one type that are meant to be separate have a
//! separator item (type 255) between them.

/// The item types pairing uses.
pub mod kind {
    pub const METHOD: u8 = 0x00;
    pub const IDENTIFIER: u8 = 0x01;
    pub const SALT: u8 = 0x02;
    pub const PUBLIC_KEY: u8 = 0x03;
    pub const PROOF: u8 = 0x04;
    pub const ENCRYPTED_DATA: u8 = 0x05;
    pub const STATE: u8 = 0x06;
    pub const ERROR: u8 = 0x07;
    pub const SIGNATURE: u8 = 0x0a;
    pub const FLAGS: u8 = 0x13;
}

/// The items in the order they were added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tlv {
    items: Vec<(u8, Vec<u8>)>,
}

impl Tlv {
    pub fn new() -> Tlv {
        Tlv::default()
    }

    /// `self` with one more item.
    pub fn with(mut self, kind: u8, value: &[u8]) -> Tlv {
        self.items.push((kind, value.to_vec()));
        self
    }

    /// The first item of `kind`.
    pub fn get(&self, kind: u8) -> Option<&[u8]> {
        self.items
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, v)| v.as_slice())
    }

    /// The bytes to send. An empty value is a single item of length zero.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, value) in &self.items {
            if value.is_empty() {
                out.extend_from_slice(&[*kind, 0]);
            }
            for piece in value.chunks(255) {
                out.push(*kind);
                // A piece is at most 255 bytes, so the conversion never falls back.
                out.push(u8::try_from(piece.len()).unwrap_or(u8::MAX));
                out.extend_from_slice(piece);
            }
        }
        out
    }

    /// The items in `bytes`; `None` when an item runs past the end.
    pub fn decode(bytes: &[u8]) -> Option<Tlv> {
        let mut tlv = Tlv::new();
        let mut at = 0;
        // The type of the last item and whether its length was 255 (a fragment may follow).
        let mut open: Option<u8> = None;
        while at < bytes.len() {
            let kind = *bytes.get(at)?;
            let length = usize::from(*bytes.get(at + 1)?);
            let value = bytes.get(at + 2..at + 2 + length)?;
            match (open, tlv.items.last_mut()) {
                (Some(previous), Some((_, last))) if previous == kind => {
                    last.extend_from_slice(value);
                }
                _ => tlv.items.push((kind, value.to_vec())),
            }
            open = (length == 255).then_some(kind);
            at += 2 + length;
        }
        Some(tlv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_round_trip() {
        let tlv = Tlv::new()
            .with(kind::STATE, &[1])
            .with(kind::METHOD, &[0])
            .with(kind::FLAGS, &[0x10]);
        assert_eq!(tlv.encode(), [6, 1, 1, 0, 1, 0, 0x13, 1, 0x10]);
        assert_eq!(Tlv::decode(&tlv.encode()), Some(tlv));
    }

    #[test]
    fn a_long_value_is_fragmented_and_joined() {
        let key: Vec<u8> = (0..384).map(|i| i as u8).collect();
        let tlv = Tlv::new()
            .with(kind::PUBLIC_KEY, &key)
            .with(kind::STATE, &[2]);
        let bytes = tlv.encode();
        // 255 + 129 bytes of key, then the state.
        assert_eq!(&bytes[..2], &[3, 255]);
        assert_eq!(&bytes[257..259], &[3, 129]);
        let back = Tlv::decode(&bytes).expect("well formed");
        assert_eq!(back.get(kind::PUBLIC_KEY), Some(key.as_slice()));
        assert_eq!(back.get(kind::STATE), Some([2].as_slice()));
    }

    #[test]
    fn an_empty_value_and_a_value_of_255_bytes_survive() {
        let tlv = Tlv::new()
            .with(kind::SALT, &[])
            .with(kind::PROOF, &[7; 255])
            .with(kind::ENCRYPTED_DATA, &[1]);
        let back = Tlv::decode(&tlv.encode()).expect("well formed");
        assert_eq!(back.get(kind::SALT), Some([].as_slice()));
        assert_eq!(back.get(kind::PROOF).map(<[u8]>::len), Some(255));
        assert_eq!(back.get(kind::ENCRYPTED_DATA), Some([1].as_slice()));
    }

    #[test]
    fn truncated_input_is_refused() {
        assert!(Tlv::decode(&[6]).is_none());
        assert!(Tlv::decode(&[6, 2, 1]).is_none());
        assert_eq!(Tlv::decode(&[]), Some(Tlv::new()));
    }

    #[test]
    fn a_missing_item_is_none() {
        let tlv = Tlv::new().with(kind::STATE, &[1]);
        assert!(tlv.get(kind::ERROR).is_none());
    }
}
