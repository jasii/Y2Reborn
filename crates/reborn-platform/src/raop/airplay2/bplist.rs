//! Binary property lists (`bplist00`), the subset AirPlay 2 speaks: dictionaries with string
//! keys, arrays, strings, data, integers, reals and booleans.
//!
//! Layout: the 8-byte magic, the objects, an offset table (one entry per object, the offset of
//! the object from the start of the file) and a 32-byte trailer (offset size, reference size,
//! object count, the top object, the offset table's offset). Each object starts with a marker
//! byte whose high nibble is its kind and whose low nibble is a size (15 means "the size follows
//! as an integer object"). Containers hold object numbers, not objects.

use std::cell::Cell;
use std::fmt;

const MAGIC: &[u8; 8] = b"bplist00";
const TRAILER: usize = 32;

/// How deep containers may nest, and how many objects a list may hold: a receiver's answer is
/// untrusted.
const MAX_DEPTH: usize = 16;
const MAX_OBJECTS: usize = 4096;
/// How many values reading may make in all, and how many bytes of text and data. A container
/// may name one object many times (a shared reference), so a small file can describe a huge
/// tree: the reading stops at these, however it is shaped.
const MAX_VALUES: usize = 8192;
const MAX_DECODED_BYTES: usize = 1 << 20;

/// A value of a property list. A dictionary keeps its keys in the order they were given.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Real(f64),
    String(String),
    Data(Vec<u8>),
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

/// Why a list could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad property list: {}", self.0)
    }
}

impl Value {
    /// The entry `key` of a dictionary.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(number) => Some(*number),
            _ => None,
        }
    }

    pub fn as_data(&self) -> Option<&[u8]> {
        match self {
            Value::Data(bytes) => Some(bytes),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(flag) => Some(*flag),
            _ => None,
        }
    }

    /// A dictionary from `(key, value)` pairs.
    pub fn dict(entries: Vec<(&str, Value)>) -> Value {
        Value::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }

    pub fn text(text: &str) -> Value {
        Value::String(text.to_owned())
    }
}

/// The bytes of `value` as a binary property list.
pub fn encode(value: &Value) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new();
    let mut flat = Flat::default();
    flat.add(value);
    // The objects are numbered as they were added; the reference size is known only now.
    let count = flat.items.len();
    let ref_size = size_for(count as u64);
    for item in &flat.items {
        objects.push(item.bytes(ref_size));
    }
    let mut out = MAGIC.to_vec();
    let mut offsets = Vec::with_capacity(count);
    for object in &objects {
        offsets.push(out.len() as u64);
        out.extend_from_slice(object);
    }
    let table_at = out.len() as u64;
    let offset_size = size_for(table_at);
    for offset in offsets {
        out.extend_from_slice(&offset.to_be_bytes()[8 - offset_size..]);
    }
    out.extend_from_slice(&[0; 6]);
    out.push(offset_size as u8);
    out.push(ref_size as u8);
    out.extend_from_slice(&(count as u64).to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&table_at.to_be_bytes());
    out
}

/// The smallest of 1, 2, 4 or 8 bytes that holds `n`.
fn size_for(n: u64) -> usize {
    match n {
        0..=0xff => 1,
        0x100..=0xffff => 2,
        0x1_0000..=0xffff_ffff => 4,
        _ => 8,
    }
}

/// An object as it will be written, with the object numbers of what it contains.
enum Item {
    Leaf(Vec<u8>),
    Array(Vec<usize>),
    Dict(Vec<usize>, Vec<usize>),
}

#[derive(Default)]
struct Flat {
    items: Vec<Item>,
}

fn header(kind: u8, length: usize, out: &mut Vec<u8>) {
    if length < 15 {
        out.push(kind | length as u8);
    } else {
        out.push(kind | 0x0f);
        out.extend_from_slice(&int_object(length as i64));
    }
}

fn int_object(n: i64) -> Vec<u8> {
    let mut out = Vec::new();
    match n {
        0..=0xff => {
            out.push(0x10);
            out.push(n as u8);
        }
        0x100..=0xffff => {
            out.push(0x11);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(0x12);
            out.extend_from_slice(&(n as u32).to_be_bytes());
        }
        _ => {
            out.push(0x13);
            out.extend_from_slice(&n.to_be_bytes());
        }
    }
    out
}

impl Flat {
    /// Add `value` and what it holds; the number of its object.
    fn add(&mut self, value: &Value) -> usize {
        let number = self.items.len();
        // A placeholder keeps the container ahead of what it holds.
        self.items.push(Item::Leaf(Vec::new()));
        let item = match value {
            Value::Bool(flag) => Item::Leaf(vec![if *flag { 0x09 } else { 0x08 }]),
            Value::Int(n) => Item::Leaf(int_object(*n)),
            Value::Real(r) => {
                let mut bytes = vec![0x23];
                bytes.extend_from_slice(&r.to_be_bytes());
                Item::Leaf(bytes)
            }
            Value::String(text) if text.is_ascii() => {
                let mut bytes = Vec::new();
                header(0x50, text.len(), &mut bytes);
                bytes.extend_from_slice(text.as_bytes());
                Item::Leaf(bytes)
            }
            Value::String(text) => {
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut bytes = Vec::new();
                header(0x60, units.len(), &mut bytes);
                for unit in units {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
                Item::Leaf(bytes)
            }
            Value::Data(data) => {
                let mut bytes = Vec::new();
                header(0x40, data.len(), &mut bytes);
                bytes.extend_from_slice(data);
                Item::Leaf(bytes)
            }
            Value::Array(items) => Item::Array(items.iter().map(|v| self.add(v)).collect()),
            Value::Dict(entries) => {
                let keys = entries
                    .iter()
                    .map(|(k, _)| self.add(&Value::String(k.clone())))
                    .collect();
                let values = entries.iter().map(|(_, v)| self.add(v)).collect();
                Item::Dict(keys, values)
            }
        };
        self.items[number] = item;
        number
    }
}

impl Item {
    fn bytes(&self, ref_size: usize) -> Vec<u8> {
        let refs = |list: &[usize], out: &mut Vec<u8>| {
            for number in list {
                out.extend_from_slice(&(*number as u64).to_be_bytes()[8 - ref_size..]);
            }
        };
        match self {
            Item::Leaf(bytes) => bytes.clone(),
            Item::Array(list) => {
                let mut out = Vec::new();
                header(0xa0, list.len(), &mut out);
                refs(list, &mut out);
                out
            }
            Item::Dict(keys, values) => {
                let mut out = Vec::new();
                header(0xd0, keys.len(), &mut out);
                refs(keys, &mut out);
                refs(values, &mut out);
                out
            }
        }
    }
}

/// The list in `bytes`.
pub fn decode(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() < MAGIC.len() + TRAILER || &bytes[..8] != MAGIC {
        return Err(Error("not a binary list"));
    }
    let trailer = &bytes[bytes.len() - TRAILER..];
    let offset_size = usize::from(trailer[6]);
    let ref_size = usize::from(trailer[7]);
    let count = be(&trailer[8..16]);
    let top = be(&trailer[16..24]);
    let table_at = be(&trailer[24..32]);
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
        return Err(Error("bad sizes"));
    }
    if count == 0 || count > MAX_OBJECTS as u64 || top >= count {
        return Err(Error("bad object count"));
    }
    let table_end = count
        .checked_mul(offset_size as u64)
        .and_then(|size| size.checked_add(table_at))
        .ok_or(Error("bad offset table"))?;
    if table_at < 8 || table_end > (bytes.len() - TRAILER) as u64 {
        return Err(Error("bad offset table"));
    }
    let reader = Reader {
        bytes: &bytes[..bytes.len() - TRAILER],
        table_at: table_at as usize,
        offset_size,
        ref_size,
        count: count as usize,
        values_left: Cell::new(MAX_VALUES),
        bytes_left: Cell::new(MAX_DECODED_BYTES),
    };
    reader.object(top as usize, 0)
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, b| (n << 8) | u64::from(*b))
}

struct Reader<'a> {
    bytes: &'a [u8],
    table_at: usize,
    offset_size: usize,
    ref_size: usize,
    count: usize,
    values_left: Cell<usize>,
    bytes_left: Cell<usize>,
}

impl Reader<'_> {
    /// Count one value made of `bytes` bytes of content against the budgets.
    fn spend(&self, bytes: usize) -> Result<(), Error> {
        let values = self.values_left.get().checked_sub(1);
        let content = self.bytes_left.get().checked_sub(bytes);
        let (Some(values), Some(content)) = (values, content) else {
            return Err(Error("too much"));
        };
        self.values_left.set(values);
        self.bytes_left.set(content);
        Ok(())
    }

    fn slice(&self, at: usize, length: usize) -> Result<&[u8], Error> {
        let end = at.checked_add(length).ok_or(Error("out of range"))?;
        self.bytes.get(at..end).ok_or(Error("out of range"))
    }

    /// The marker's size, and where the object's content starts.
    fn sized(&self, at: usize, marker: u8) -> Result<(usize, usize), Error> {
        let low = usize::from(marker & 0x0f);
        if low != 0x0f {
            return Ok((low, at + 1));
        }
        let mark = *self.bytes.get(at + 1).ok_or(Error("out of range"))?;
        if mark >> 4 != 1 {
            return Err(Error("bad size"));
        }
        let width = 1usize << (mark & 0x0f);
        if width > 4 {
            return Err(Error("bad size"));
        }
        let length = be(self.slice(at + 2, width)?) as usize;
        Ok((length, at + 2 + width))
    }

    fn object(&self, number: usize, depth: usize) -> Result<Value, Error> {
        if depth > MAX_DEPTH || number >= self.count {
            return Err(Error("too deep"));
        }
        self.spend(0)?;
        let entry = self.table_at + number * self.offset_size;
        let at = be(self.slice(entry, self.offset_size)?) as usize;
        let marker = *self.bytes.get(at).ok_or(Error("out of range"))?;
        match marker >> 4 {
            0x0 => match marker {
                0x08 => Ok(Value::Bool(false)),
                0x09 => Ok(Value::Bool(true)),
                _ => Err(Error("unsupported value")),
            },
            0x1 => {
                let width = 1usize << (marker & 0x0f);
                if width > 16 {
                    return Err(Error("bad integer"));
                }
                let bytes = self.slice(at + 1, width)?;
                // The 16-byte form is how Apple's lists hold a 64-bit unsigned (the feature
                // flags): its upper half must be empty.
                let (high, low) = bytes.split_at(bytes.len().saturating_sub(8));
                if high.iter().any(|b| *b != 0) {
                    return Err(Error("bad integer"));
                }
                // Only the 8-byte form is signed: its bits are the two's complement.
                Ok(Value::Int(be(low) as i64))
            }
            0x2 => match marker & 0x0f {
                2 => {
                    let raw = self.slice(at + 1, 4)?;
                    Ok(Value::Real(f64::from(f32::from_be_bytes([
                        raw[0], raw[1], raw[2], raw[3],
                    ]))))
                }
                3 => {
                    let raw = self.slice(at + 1, 8)?;
                    let mut eight = [0u8; 8];
                    eight.copy_from_slice(raw);
                    Ok(Value::Real(f64::from_be_bytes(eight)))
                }
                _ => Err(Error("bad real")),
            },
            0x4 => {
                let (length, start) = self.sized(at, marker)?;
                self.spend(length)?;
                Ok(Value::Data(self.slice(start, length)?.to_vec()))
            }
            0x5 => {
                let (length, start) = self.sized(at, marker)?;
                self.spend(length)?;
                let raw = self.slice(start, length)?;
                String::from_utf8(raw.to_vec())
                    .map(Value::String)
                    .map_err(|_| Error("bad text"))
            }
            0x6 => {
                let (length, start) = self.sized(at, marker)?;
                let size = length.checked_mul(2).ok_or(Error("bad text"))?;
                self.spend(size)?;
                let raw = self.slice(start, size)?;
                let (pairs, _) = raw.as_chunks::<2>();
                let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
                String::from_utf16(&units)
                    .map(Value::String)
                    .map_err(|_| Error("bad text"))
            }
            0xa => {
                let (length, start) = self.sized(at, marker)?;
                let refs = self.refs(start, length)?;
                refs.into_iter()
                    .map(|n| self.object(n, depth + 1))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Value::Array)
            }
            0xd => {
                let (length, start) = self.sized(at, marker)?;
                let refs = self.refs(start, length.checked_mul(2).ok_or(Error("bad size"))?)?;
                let (keys, values) = refs.split_at(length);
                let mut entries = Vec::with_capacity(length);
                for (key, value) in keys.iter().zip(values) {
                    let Value::String(name) = self.object(*key, depth + 1)? else {
                        return Err(Error("a key that is not text"));
                    };
                    entries.push((name, self.object(*value, depth + 1)?));
                }
                Ok(Value::Dict(entries))
            }
            _ => Err(Error("unsupported value")),
        }
    }

    fn refs(&self, start: usize, count: usize) -> Result<Vec<usize>, Error> {
        let raw = self.slice(
            start,
            count.checked_mul(self.ref_size).ok_or(Error("bad size"))?,
        )?;
        Ok(raw
            .chunks_exact(self.ref_size)
            .map(|chunk| be(chunk) as usize)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        Value::dict(vec![
            ("name", Value::text("Reborn")),
            ("port", Value::Int(7000)),
            ("big", Value::Int(1 << 40)),
            ("negative", Value::Int(-5)),
            ("flag", Value::Bool(true)),
            ("off", Value::Bool(false)),
            ("ratio", Value::Real(0.5)),
            ("key", Value::Data((0..40).collect())),
            ("accent", Value::text("café")),
            (
                "streams",
                Value::Array(vec![Value::dict(vec![("type", Value::Int(96))])]),
            ),
        ])
    }

    /// A list of `levels` arrays, each naming the next one eight times, then a number: a few
    /// hundred bytes that describe 8 to the power of `levels` values.
    fn shared_references(levels: u8) -> Vec<u8> {
        let mut bytes = b"bplist00".to_vec();
        let mut offsets = Vec::new();
        for level in 0..levels {
            offsets.push(bytes.len() as u8);
            bytes.push(0xa8);
            bytes.extend_from_slice(&[level + 1; 8]);
        }
        offsets.push(bytes.len() as u8);
        bytes.extend_from_slice(&[0x10, 0x01]);
        let table_at = bytes.len() as u8;
        bytes.extend_from_slice(&offsets);
        bytes.extend_from_slice(&[0; 6]);
        bytes.extend_from_slice(&[1, 1]);
        bytes.extend_from_slice(&u64::from(levels + 1).to_be_bytes());
        bytes.extend_from_slice(&0u64.to_be_bytes());
        bytes.extend_from_slice(&u64::from(table_at).to_be_bytes());
        bytes
    }

    #[test]
    fn shared_references_cannot_make_a_huge_tree() {
        // Shallow enough to be read in full: 8 + 64 + 512 values.
        assert!(decode(&shared_references(3)).is_ok());
        // Within the depth limit but 8^14 values if followed: refused, quickly.
        let started = std::time::Instant::now();
        assert_eq!(decode(&shared_references(14)), Err(Error("too much")));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn a_list_round_trips() {
        let value = sample();
        assert_eq!(decode(&encode(&value)), Ok(value));
    }

    #[test]
    fn a_small_list_has_the_known_bytes() {
        // {"a": 1} as `plutil -convert binary1` writes it.
        let expected: &[u8] = &[
            0x62, 0x70, 0x6c, 0x69, 0x73, 0x74, 0x30, 0x30, // bplist00
            0xd1, 0x01, 0x02, // a dictionary of one: key 1, value 2
            0x51, 0x61, // "a"
            0x10, 0x01, // 1
            0x08, 0x0b, 0x0d, // the offset table
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, // the trailer: sizes 1 and 1
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, // three objects
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // the top object
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0f, // the table's offset
        ];
        let value = Value::dict(vec![("a", Value::Int(1))]);
        assert_eq!(encode(&value), expected);
        assert_eq!(decode(expected), Ok(value));
    }

    #[test]
    fn long_strings_and_data_carry_their_length_as_an_integer() {
        let text = "x".repeat(300);
        let data: Vec<u8> = (0..=255).collect();
        let value = Value::Array(vec![Value::String(text), Value::Data(data)]);
        assert_eq!(decode(&encode(&value)), Ok(value));
    }

    #[test]
    fn many_objects_need_wider_references() {
        let list = Value::Array((0..400).map(Value::Int).collect());
        assert_eq!(decode(&encode(&list)), Ok(list));
    }

    #[test]
    fn values_are_found_by_key_and_kind() {
        let value = sample();
        assert_eq!(value.get("port").and_then(Value::as_int), Some(7000));
        assert_eq!(value.get("name").and_then(Value::as_str), Some("Reborn"));
        assert_eq!(value.get("flag").and_then(Value::as_bool), Some(true));
        assert_eq!(
            value.get("key").and_then(Value::as_data).map(<[u8]>::len),
            Some(40)
        );
        assert!(value.get("missing").is_none());
        assert!(value.get("port").and_then(Value::as_str).is_none());
        let first = value
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(|stream| stream.get("type"))
            .and_then(Value::as_int);
        assert_eq!(first, Some(96));
    }

    #[test]
    fn damaged_lists_are_refused() {
        let good = encode(&sample());
        assert!(decode(&[]).is_err());
        assert!(decode(b"notaplist-notaplist-notaplist-notaplist").is_err());
        for cut in [9, good.len() / 2, good.len() - 1] {
            assert!(decode(&good[..cut]).is_err());
        }
        // A top object past the end.
        let mut bad = good.clone();
        let at = bad.len() - 16;
        bad[at..at + 8].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(decode(&bad).is_err());
        // An object that points at itself is cut off by the depth limit.
        let looped: Vec<u8> = [
            b"bplist00".as_slice(),
            &[0xa1, 0x00, 0x08],
            &[0; 6],
            &[1, 1],
            &1u64.to_be_bytes(),
            &0u64.to_be_bytes(),
            &10u64.to_be_bytes(),
        ]
        .concat();
        assert!(decode(&looped).is_err());
    }

    #[test]
    fn a_16_byte_integer_with_an_empty_upper_half_is_read() {
        // {"f": 0x5c340_401c4a00} the way a receiver writes its feature flags.
        let mut bytes = b"bplist00".to_vec();
        bytes.extend_from_slice(&[0xd1, 0x01, 0x02, 0x51, b'f', 0x14]);
        bytes.extend_from_slice(&[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0x05, 0xc3, 0x40, 0x40, 0x1c, 0x4a, 0,
        ]);
        let table_at = bytes.len() as u8;
        bytes.extend_from_slice(&[8, 11, 13]);
        bytes.extend_from_slice(&[0; 6]);
        bytes.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, table_at]);
        let value = decode(&bytes).unwrap();
        assert_eq!(
            value.get("f").and_then(Value::as_int),
            Some(0x5c340_401c4a00)
        );
        let mut wide = bytes.clone();
        wide[8 + 6 + 1] = 1;
        assert!(decode(&wide).is_err());
    }
}
