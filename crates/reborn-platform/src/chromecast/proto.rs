//! The CASTV2 wire format: a 4-byte big-endian length, then a protobuf `CastMessage`.
//!
//! ```text
//! message CastMessage {
//!   required ProtocolVersion protocol_version = 1;  // CASTV2_1_0 = 0
//!   required string source_id = 2;
//!   required string destination_id = 3;
//!   required string namespace = 4;
//!   required PayloadType payload_type = 5;          // STRING = 0, BINARY = 1
//!   optional string payload_utf8 = 6;
//!   optional bytes payload_binary = 7;
//! }
//! ```
//!
//! Encoder and decoder are written by hand: the message has seven fields and nothing else
//! of protobuf is needed. The decoder skips fields it does not know and refuses anything
//! cut short or larger than [`MAX_MESSAGE`].

/// The largest message accepted from a receiver (the Cast protocol itself stops at 64 KiB).
pub const MAX_MESSAGE: usize = 1 << 20;

const FIELD_PROTOCOL_VERSION: u64 = 1;
const FIELD_SOURCE: u64 = 2;
const FIELD_DESTINATION: u64 = 3;
const FIELD_NAMESPACE: u64 = 4;
const FIELD_PAYLOAD_TYPE: u64 = 5;
const FIELD_PAYLOAD_TEXT: u64 = 6;
const FIELD_PAYLOAD_BINARY: u64 = 7;

const WIRE_VARINT: u64 = 0;
const WIRE_FIXED64: u64 = 1;
const WIRE_LENGTH: u64 = 2;
const WIRE_FIXED32: u64 = 5;

/// What a message carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Text(String),
    Binary(Vec<u8>),
}

/// One Cast message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastMessage {
    pub source: String,
    pub destination: String,
    pub namespace: String,
    pub payload: Payload,
}

/// Why bytes are not a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    TooLarge,
    BadVarint,
    BadWireType,
    BadText,
    MissingField,
}

impl DecodeError {
    pub fn text(self) -> &'static str {
        match self {
            DecodeError::Truncated => "message cut short",
            DecodeError::TooLarge => "message too large",
            DecodeError::BadVarint => "bad number in message",
            DecodeError::BadWireType => "unknown field type in message",
            DecodeError::BadText => "text in message is not UTF-8",
            DecodeError::MissingField => "message misses a field",
        }
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_key(out: &mut Vec<u8>, field: u64, wire: u64) {
    put_varint(out, field << 3 | wire);
}

pub(super) fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_key(out, field, WIRE_LENGTH);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

impl CastMessage {
    /// A text message from `source` to `destination` on `namespace`.
    pub fn text(source: &str, destination: &str, namespace: &str, payload: String) -> Self {
        CastMessage {
            source: source.into(),
            destination: destination.into(),
            namespace: namespace.into(),
            payload: Payload::Text(payload),
        }
    }

    /// The protobuf bytes, without the length prefix.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        put_key(&mut out, FIELD_PROTOCOL_VERSION, WIRE_VARINT);
        put_varint(&mut out, 0);
        put_bytes(&mut out, FIELD_SOURCE, self.source.as_bytes());
        put_bytes(&mut out, FIELD_DESTINATION, self.destination.as_bytes());
        put_bytes(&mut out, FIELD_NAMESPACE, self.namespace.as_bytes());
        put_key(&mut out, FIELD_PAYLOAD_TYPE, WIRE_VARINT);
        match &self.payload {
            Payload::Text(text) => {
                put_varint(&mut out, 0);
                put_bytes(&mut out, FIELD_PAYLOAD_TEXT, text.as_bytes());
            }
            Payload::Binary(bytes) => {
                put_varint(&mut out, 1);
                put_bytes(&mut out, FIELD_PAYLOAD_BINARY, bytes);
            }
        }
        out
    }

    /// The frame as it goes on the wire: length prefix, then the message.
    pub fn frame(&self) -> Vec<u8> {
        let body = self.encode();
        let mut out = Vec::with_capacity(body.len() + 4);
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }

    /// Read a message from protobuf bytes (without the length prefix).
    pub fn decode(bytes: &[u8]) -> Result<CastMessage, DecodeError> {
        let mut reader = Reader { bytes, at: 0 };
        let mut source = None;
        let mut destination = None;
        let mut namespace = None;
        let mut payload_type = 0;
        let mut text = None;
        let mut binary = None;
        while reader.at < bytes.len() {
            let key = reader.varint()?;
            let (field, wire) = (key >> 3, key & 7);
            match (field, wire) {
                (FIELD_SOURCE, WIRE_LENGTH) => source = Some(reader.string()?),
                (FIELD_DESTINATION, WIRE_LENGTH) => destination = Some(reader.string()?),
                (FIELD_NAMESPACE, WIRE_LENGTH) => namespace = Some(reader.string()?),
                (FIELD_PAYLOAD_TYPE, WIRE_VARINT) => payload_type = reader.varint()?,
                (FIELD_PAYLOAD_TEXT, WIRE_LENGTH) => text = Some(reader.string()?),
                (FIELD_PAYLOAD_BINARY, WIRE_LENGTH) => binary = Some(reader.slice()?.to_vec()),
                (_, WIRE_VARINT) => {
                    reader.varint()?;
                }
                (_, WIRE_FIXED64) => reader.skip(8)?,
                (_, WIRE_LENGTH) => {
                    reader.slice()?;
                }
                (_, WIRE_FIXED32) => reader.skip(4)?,
                _ => return Err(DecodeError::BadWireType),
            }
        }
        let payload = match (payload_type, text, binary) {
            (1, _, Some(bytes)) => Payload::Binary(bytes),
            (_, Some(text), _) => Payload::Text(text),
            _ => return Err(DecodeError::MissingField),
        };
        Ok(CastMessage {
            source: source.ok_or(DecodeError::MissingField)?,
            destination: destination.ok_or(DecodeError::MissingField)?,
            namespace: namespace.ok_or(DecodeError::MissingField)?,
            payload,
        })
    }
}

pub(super) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    pub(super) fn more(&self) -> bool {
        self.at < self.bytes.len()
    }
    pub(super) fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *self.bytes.get(self.at).ok_or(DecodeError::Truncated)?;
            self.at += 1;
            if shift == 63 && byte > 1 {
                return Err(DecodeError::BadVarint);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::BadVarint)
    }

    pub(super) fn slice(&mut self) -> Result<&'a [u8], DecodeError> {
        let length = usize::try_from(self.varint()?).map_err(|_| DecodeError::TooLarge)?;
        let end = self.at.checked_add(length).ok_or(DecodeError::TooLarge)?;
        let slice = self.bytes.get(self.at..end).ok_or(DecodeError::Truncated)?;
        self.at = end;
        Ok(slice)
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        String::from_utf8(self.slice()?.to_vec()).map_err(|_| DecodeError::BadText)
    }

    fn skip(&mut self, count: usize) -> Result<(), DecodeError> {
        let end = self.at.checked_add(count).ok_or(DecodeError::Truncated)?;
        if end > self.bytes.len() {
            return Err(DecodeError::Truncated);
        }
        self.at = end;
        Ok(())
    }
}

/// Take the next whole frame off the front of `buffer`: `Ok(None)` while it is incomplete.
pub fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<CastMessage>, DecodeError> {
    let Some(prefix) = buffer.get(..4) else {
        return Ok(None);
    };
    let length = u32::from_be_bytes([prefix[0], prefix[1], prefix[2], prefix[3]]) as usize;
    if length > MAX_MESSAGE {
        return Err(DecodeError::TooLarge);
    }
    let Some(body) = buffer.get(4..4 + length) else {
        return Ok(None);
    };
    let message = CastMessage::decode(body);
    buffer.drain(..4 + length);
    message.map(Some)
}
