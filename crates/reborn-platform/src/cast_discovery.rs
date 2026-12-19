//! Finding the Chromecasts and AirPlay receivers on the Wi-Fi network (multicast DNS).
//!
//! One-shot DNS-SD queries over UDP to 224.0.0.251:5353 for `_googlecast._tcp.local`,
//! `_raop._tcp.local` and `_airplay._tcp.local`. The queries come from an ordinary port and
//! ask for a unicast answer (RFC 6762 section 5.4 and 6.7), so nothing has to listen on port
//! 5353 and no Avahi is needed. The answers (PTR, SRV, TXT and A records, names compressed
//! as RFC 1035 section 4.1.4 describes) are merged into one [`CastDevice`] per receiver.
//!
//! The module uses `std` only and nothing else of the crate, so `examples/cast_scan.rs` can
//! include the file and run on a computer that cannot build the rest of the platform crate.
//!
//! # AirPlay 1 and AirPlay 2
//!
//! A receiver may announce two services: `_raop._tcp` (instance name `<MAC>@<Name>`, the
//! audio service of AirPlay 1) and `_airplay._tcp` (instance name `<Name>`, TXT
//! `deviceid=<MAC with colons>`). The MAC pairs the two records of one device. Both carry a
//! feature bit set (`ft` in RAOP, `features` in AirPlay: two hexadecimal words, low then
//! high, `0x4A7FCA00,0xBC354BD0`). From the public AirPlay notes (openairplay's "unofficial
//! AirPlay specification" and Emanuele Cozzi's "AirPlay 2 internals") a receiver speaks
//! AirPlay 2 when bit 38 (SupportsUnifiedMediaControl) or bit 48 (SupportsTransientPairing)
//! is set; the older receivers (AirPort Express, shairport-sync before version 4) have
//! neither. Bits 40 (SupportsBufferedAudio) and 41 (SupportsPTP) come with them but are not
//! tested.
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

/// The multicast group and port of multicast DNS.
pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const PORT: u16 = 5353;

pub const CAST_SERVICE: &str = "_googlecast._tcp.local";
pub const RAOP_SERVICE: &str = "_raop._tcp.local";
pub const AIRPLAY_SERVICE: &str = "_airplay._tcp.local";

/// The AirPlay feature bits that mark an AirPlay 2 receiver (see the module notes).
pub const FEATURE_UNIFIED_MEDIA_CONTROL: u32 = 38;
pub const FEATURE_TRANSIENT_PAIRING: u32 = 48;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
/// The class IN, with the top bit asking for a unicast answer in a question.
const CLASS_IN: u16 = 1;
const UNICAST_ANSWER: u16 = 0x8000;
/// What a datagram, a name and the instances of one service may take.
const MAX_PACKET: usize = 9000;
const MAX_QUERY: usize = 1200;
const MAX_JUMPS: usize = 16;
const MAX_INSTANCES: usize = 64;
const MAX_TXT: usize = 32;

/// What a receiver speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Chromecast,
    AirPlay1,
    AirPlay2,
}

/// One receiver on the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastDevice {
    /// Stable between scans: a Chromecast's `id`, an AirPlay receiver's MAC (lower case, no
    /// separators).
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub address: Ipv4Addr,
    /// The port of the service that plays for `kind`: 8009 for a Chromecast, the AirPlay
    /// service's for AirPlay 2, the RAOP service's for AirPlay 1.
    pub port: u16,
    /// The RAOP service's port when the receiver has one (the fallback of an AirPlay 2
    /// receiver).
    pub raop_port: Option<u16>,
    /// Video service, which can differ from the RAOP audio endpoint.
    pub airplay_video: Option<(Ipv4Addr, u16)>,
    /// The TXT records of the service `port` belongs to, then the other service's new keys.
    pub txt: Vec<(String, String)>,
}

/// Video capabilities are independent of the RAOP audio protocol.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PhotoMode {
    #[default]
    Automatic,
    Native,
    Mirror,
    Video,
}

#[derive(Clone, Default)]
pub struct VideoHints {
    pub photo_mode: PhotoMode,
    pub native_confirmed: bool,
    pub apple_tv: bool,
    /// Last confirmed movie route, never applied to audio.
    pub prefer_queue: Option<bool>,
    pub features: u64,
    pub device_id: Option<String>,
}

// Extended flags are a little-endian bitmap, not two hexadecimal words.
pub(crate) fn extended_features(text: &str) -> u64 {
    if text.len() > 256 || text.len() % 4 == 1 {
        return 0;
    }
    let mut padded = text.to_owned();
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    openssl::base64::decode_block(&padded).map_or(0, |bytes| feature_bytes(&bytes))
}

pub(crate) fn feature_bytes(bytes: &[u8]) -> u64 {
    bytes.first_chunk().copied().map_or(0, u64::from_le_bytes)
}

impl CastDevice {
    fn video_flags(&self) -> u64 {
        let flags = ["features", "ft"]
            .iter()
            .filter_map(|k| txt_value(&self.txt, k))
            .map(features)
            .fold(0, |a, b| a | b);
        if flags == 0 {
            txt_value(&self.txt, "fex").map_or(0, extended_features)
        } else {
            flags
        }
    }

    pub fn video_endpoint(&self) -> (Ipv4Addr, u16) {
        self.airplay_video.unwrap_or((
            self.address,
            if self.kind == Kind::AirPlay2 {
                self.port
            } else {
                7000
            },
        ))
    }

    pub fn video_hints(&self) -> VideoHints {
        let features = self.video_flags();
        let device_id = txt_value(&self.txt, "deviceid")
            .and_then(mac_of)
            .or_else(|| mac_of(&self.id))
            .map(|s| {
                (0..6)
                    .map(|i| s[2 * i..2 * i + 2].to_ascii_uppercase())
                    .collect::<Vec<_>>()
                    .join(":")
            });
        VideoHints {
            apple_tv: self.apple_tv(),
            photo_mode: PhotoMode::Automatic,
            native_confirmed: false,
            prefer_queue: None,
            features,
            device_id,
        }
    }

    fn apple_tv(&self) -> bool {
        ["model", "am"]
            .iter()
            .any(|key| txt_value(&self.txt, key).is_some_and(|model| model.starts_with("AppleTV")))
    }

    /// AirPlay advertises still photos separately from video and mirroring.
    /// Allow older devices without a feature list to negotiate directly.
    pub fn can_show_photo(&self) -> bool {
        if self.kind == Kind::Chromecast {
            return self.can_show_video();
        }
        let flags = self.video_flags();
        // Some Apple TVs advertise video without either legacy photo bit.
        // Let the actual photo request decide, without probing speakers.
        flags == 0
            || flags & ((1 << 1) | (1 << 13)) != 0
            || self.apple_tv()
            || (self.paired_video() && flags & (1 | (1 << 4) | (1 << 49)) != 0)
    }

    pub fn paired_video(&self) -> bool {
        self.kind == Kind::AirPlay2 || self.video_flags() & (1 << 49) != 0
    }

    /// Keep legacy receivers with no usable capabilities. Only hide known speakers.
    pub fn can_show_video(&self) -> bool {
        match self.kind {
            Kind::Chromecast => {
                // Google Cast ca is decimal: video out, audio out and multizone group.
                let flags = txt_value(&self.txt, "ca")
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                flags & 1 != 0 || flags & ((1 << 2) | (1 << 5)) == 0
            }
            Kind::AirPlay1 | Kind::AirPlay2 => {
                // Video, HLS or VideoV2 take precedence over the audio bit.
                let flags = self.video_flags();
                flags & (1 | (1 << 4) | (1 << 49)) != 0 || flags & (1 << 9) == 0
            }
        }
    }
}

/// A DNS name as its labels. A label may hold a dot (an instance name: "Kitchen v2.0").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name(Vec<String>);

impl Name {
    /// A service or host name written with dots (`_raop._tcp.local`).
    pub fn dotted(text: &str) -> Name {
        Name(
            text.split('.')
                .filter(|label| !label.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }
    pub fn labels(&self) -> &[String] {
        &self.0
    }
    /// The instance's own label: the first.
    pub fn first(&self) -> &str {
        self.0.first().map_or("", String::as_str)
    }
    /// The case-insensitive identity.
    fn key(&self) -> String {
        self.0.join("\u{1}").to_lowercase()
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("."))
    }
}

/// The data of a record this module reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    Ptr(Name),
    Srv { port: u16, target: Name },
    Txt(Vec<(String, String)>),
    A(Ipv4Addr),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    pub ttl: u32,
    pub data: Data,
}

fn u16_at(packet: &[u8], at: usize) -> Option<u16> {
    let bytes = packet.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn u32_at(packet: &[u8], at: usize) -> Option<u32> {
    let bytes = packet.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The name at `at`, following compression pointers, and the offset after it in place.
fn read_name(packet: &[u8], at: usize) -> Option<(Name, usize)> {
    let mut labels = Vec::new();
    let mut cursor = at;
    let mut resume = None;
    let mut jumps = 0;
    let mut total = 0;
    loop {
        let length = *packet.get(cursor)?;
        match length & 0xC0 {
            0x00 => {
                if length == 0 {
                    return Some((Name(labels), resume.unwrap_or(cursor + 1)));
                }
                let start = cursor + 1;
                let text = packet.get(start..start + usize::from(length))?;
                total += text.len() + 1;
                if total > 255 {
                    return None;
                }
                labels.push(String::from_utf8_lossy(text).into_owned());
                cursor = start + usize::from(length);
            }
            0xC0 => {
                let target = usize::from(u16_at(packet, cursor)? & 0x3FFF);
                resume.get_or_insert(cursor + 2);
                jumps += 1;
                // A pointer must go backwards: a loop or a forward pointer is garbage.
                if jumps > MAX_JUMPS || target >= cursor {
                    return None;
                }
                cursor = target;
            }
            _ => return None,
        }
    }
}

/// The strings of a TXT record as `(key, value)`; a string without `=` is a key with no value.
fn read_txt(data: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut at = 0;
    while let Some(&length) = data.get(at) {
        let Some(text) = data.get(at + 1..at + 1 + usize::from(length)) else {
            break;
        };
        at += 1 + usize::from(length);
        let text = String::from_utf8_lossy(text);
        let (key, value) = text.split_once('=').unwrap_or((&text, ""));
        if !key.is_empty() && pairs.len() < MAX_TXT {
            pairs.push((key.to_lowercase(), value.to_owned()));
        }
    }
    pairs
}

/// The records of a response: its answers, authority and additional sections. `None` for
/// anything that is not a well-formed response; records of other types are left out.
pub fn parse(packet: &[u8]) -> Option<Vec<Record>> {
    let flags = u16_at(packet, 2)?;
    if flags & 0x8000 == 0 {
        return None;
    }
    let questions = usize::from(u16_at(packet, 4)?);
    let records = (6..=10)
        .step_by(2)
        .map(|at| u16_at(packet, at).map(usize::from))
        .sum::<Option<usize>>()?;
    let mut at = 12;
    for _ in 0..questions {
        let (_, next) = read_name(packet, at)?;
        at = next.checked_add(4)?;
    }
    let mut found = Vec::new();
    for _ in 0..records {
        let (name, next) = read_name(packet, at)?;
        let kind = u16_at(packet, next)?;
        let ttl = u32_at(packet, next + 4)?;
        let length = usize::from(u16_at(packet, next + 8)?);
        let start = next + 10;
        let data = packet.get(start..start.checked_add(length)?)?;
        at = start + length;
        let data = match kind {
            TYPE_PTR => read_name(packet, start).map(|(n, _)| Data::Ptr(n)),
            TYPE_SRV => u16_at(packet, start + 4)
                .zip(read_name(packet, start + 6))
                .map(|(port, (target, _))| Data::Srv { port, target }),
            TYPE_TXT => Some(Data::Txt(read_txt(data))),
            TYPE_A => match data {
                [a, b, c, d] => Some(Data::A(Ipv4Addr::new(*a, *b, *c, *d))),
                _ => None,
            },
            _ => None,
        };
        if let Some(data) = data {
            found.push(Record { name, ttl, data });
        }
    }
    Some(found)
}

/// One question of a query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub name: Name,
    pub kind: u16,
}

impl Question {
    pub fn ptr(service: &str) -> Question {
        Question {
            name: Name::dotted(service),
            kind: TYPE_PTR,
        }
    }
}

/// A query for `questions`, asking for unicast answers. Questions that do not fit (a label
/// over 63 bytes, a packet over 1200 bytes) are left out.
pub fn query(questions: &[Question]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut count = 0u16;
    for question in questions {
        let mut part = Vec::new();
        let fits = question.name.labels().iter().all(|label| {
            let bytes = label.as_bytes();
            let ok = !bytes.is_empty() && bytes.len() <= 63;
            if ok {
                part.push(bytes.len() as u8);
                part.extend_from_slice(bytes);
            }
            ok
        });
        part.push(0);
        part.extend_from_slice(&question.kind.to_be_bytes());
        part.extend_from_slice(&(CLASS_IN | UNICAST_ANSWER).to_be_bytes());
        if fits && 12 + body.len() + part.len() <= MAX_QUERY {
            body.extend_from_slice(&part);
            count += 1;
        }
    }
    let mut packet = vec![0u8; 4];
    packet.extend_from_slice(&count.to_be_bytes());
    packet.extend_from_slice(&[0u8; 6]);
    packet.extend_from_slice(&body);
    packet
}

/// The service a service name stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Service {
    Cast,
    Raop,
    AirPlay,
}

impl Service {
    const ALL: [Service; 3] = [Service::Cast, Service::Raop, Service::AirPlay];
    fn name(self) -> &'static str {
        match self {
            Service::Cast => CAST_SERVICE,
            Service::Raop => RAOP_SERVICE,
            Service::AirPlay => AIRPLAY_SERVICE,
        }
    }
    fn of(name: &Name) -> Option<Service> {
        let key = name.key();
        Service::ALL
            .into_iter()
            .find(|service| Name::dotted(service.name()).key() == key)
    }
}

/// Everything heard so far, by name.
#[derive(Debug, Default)]
pub struct Directory {
    /// Instance names (`Name._raop._tcp.local`) of each service.
    instances: HashMap<String, Vec<Name>>,
    services: HashMap<String, (Name, u16)>,
    texts: HashMap<String, Vec<(String, String)>>,
    addresses: HashMap<String, Ipv4Addr>,
}

/// An instance with what is known of it.
struct Found {
    name: String,
    mac: Option<String>,
    address: Ipv4Addr,
    port: u16,
    txt: Vec<(String, String)>,
    features: u64,
}

fn txt_value<'a>(txt: &'a [(String, String)], key: &str) -> Option<&'a str> {
    txt.iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// `0x4A7FCA00,0xBC354BD0` (low word, high word) as 64 bits; one word is the low half.
pub fn features(text: &str) -> u64 {
    let word = |part: &str| {
        let digits = part.trim();
        let digits = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits);
        u64::from_str_radix(digits, 16).unwrap_or(0) & 0xFFFF_FFFF
    };
    let mut parts = text.split(',');
    let low = parts.next().map_or(0, word);
    let high = parts.next().map_or(0, word);
    low | high << 32
}

/// A MAC written `AA:BB:CC:DD:EE:FF` or `AABBCCDDEEFF`, as twelve lower-case digits.
fn mac_of(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .filter(|c| *c != ':' && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (digits.len() == 12 && digits.chars().all(|c| c.is_ascii_hexdigit())).then_some(digits)
}

fn airplay2(features: u64) -> bool {
    let has = |bit: u32| features >> bit & 1 == 1;
    has(FEATURE_UNIFIED_MEDIA_CONTROL) || has(FEATURE_TRANSIENT_PAIRING)
}

impl Directory {
    /// Take in the records of a response; whether anything new was learnt. Only what answers
    /// our questions is kept: the pointers of the three services, then the service and text
    /// records of the instances they name, then the addresses of the hosts those name. Whatever
    /// else a response carries is dropped, so the directory cannot grow beyond the instances of
    /// the three services.
    pub fn absorb(&mut self, mut records: Vec<Record>) -> bool {
        let rank = |data: &Data| match data {
            Data::Ptr(_) => 0,
            Data::Srv { .. } | Data::Txt(_) => 1,
            Data::A(_) => 2,
        };
        records.sort_by_key(|record| rank(&record.data));
        let mut changed = false;
        for record in records {
            let key = record.name.key();
            changed |= match record.data {
                Data::Ptr(instance) => self.absorb_ptr(&record.name, instance, record.ttl),
                Data::Srv { port, target } if self.is_instance(&key) => {
                    let new = (target, port);
                    self.services.insert(key, new.clone()) != Some(new)
                }
                Data::Txt(txt) if self.is_instance(&key) => {
                    self.texts.insert(key, txt.clone()) != Some(txt)
                }
                Data::A(address) if self.is_host(&key) => {
                    self.addresses.insert(key, address) != Some(address)
                }
                Data::Srv { .. } | Data::Txt(_) | Data::A(_) => false,
            };
        }
        self.prune();
        changed
    }

    fn is_instance(&self, key: &str) -> bool {
        self.instances
            .values()
            .flatten()
            .any(|instance| instance.key() == key)
    }

    fn is_host(&self, key: &str) -> bool {
        self.services
            .iter()
            .any(|(instance, (target, _))| target.key() == key && self.is_instance(instance))
    }

    /// Forget what no instance heard of refers to any more (a goodbye, a host that changed).
    fn prune(&mut self) {
        let instances: Vec<String> = self.instances.values().flatten().map(Name::key).collect();
        self.services.retain(|key, _| instances.contains(key));
        self.texts.retain(|key, _| instances.contains(key));
        let hosts: Vec<String> = self
            .services
            .values()
            .map(|(target, _)| target.key())
            .collect();
        self.addresses.retain(|key, _| hosts.contains(key));
    }

    fn absorb_ptr(&mut self, service: &Name, instance: Name, ttl: u32) -> bool {
        let Some(known) = Service::of(service) else {
            return false;
        };
        let list = self.instances.entry(known.name().to_owned()).or_default();
        let at = list.iter().position(|n| n.key() == instance.key());
        match (at, ttl) {
            // A goodbye.
            (Some(i), 0) => {
                list.remove(i);
                true
            }
            (None, t) if t > 0 && list.len() < MAX_INSTANCES => {
                list.push(instance);
                true
            }
            _ => false,
        }
    }

    /// What is still missing about the instances and hosts heard of: ask for it by name.
    pub fn follow_ups(&self) -> Vec<Question> {
        let mut questions = Vec::new();
        let mut hosts = Vec::new();
        for instance in self.instances.values().flatten() {
            match self.services.get(&instance.key()) {
                None => questions.push(Question {
                    name: instance.clone(),
                    kind: TYPE_SRV,
                }),
                Some((target, _)) if !self.addresses.contains_key(&target.key()) => {
                    hosts.push(target.clone());
                }
                Some(_) => {}
            }
            if !self.texts.contains_key(&instance.key()) {
                questions.push(Question {
                    name: instance.clone(),
                    kind: TYPE_TXT,
                });
            }
        }
        hosts.dedup();
        questions.extend(
            hosts
                .into_iter()
                .map(|name| Question { name, kind: TYPE_A }),
        );
        questions
    }

    fn found(&self, service: Service) -> Vec<Found> {
        let Some(list) = self.instances.get(service.name()) else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|instance| {
                let (target, port) = self.services.get(&instance.key())?;
                let address = *self.addresses.get(&target.key())?;
                let txt = self.texts.get(&instance.key()).cloned().unwrap_or_default();
                let label = instance.first();
                let (mac, name) = match service {
                    Service::Raop => match label.split_once('@') {
                        Some((mac, name)) => (mac_of(mac), name),
                        None => (None, label),
                    },
                    Service::AirPlay => (txt_value(&txt, "deviceid").and_then(mac_of), label),
                    Service::Cast => (None, label),
                };
                let words = match service {
                    Service::Raop => txt_value(&txt, "ft"),
                    Service::AirPlay => txt_value(&txt, "features"),
                    Service::Cast => None,
                };
                Some(Found {
                    name: name.to_owned(),
                    mac,
                    address,
                    port: *port,
                    features: words.map_or_else(
                        || txt_value(&txt, "fex").map_or(0, extended_features),
                        features,
                    ),
                    txt,
                })
            })
            .collect()
    }

    /// The receivers heard of that are resolved to an address, A to Z.
    pub fn devices(&self) -> Vec<CastDevice> {
        let mut devices: Vec<CastDevice> = self
            .found(Service::Cast)
            .into_iter()
            .map(|found| CastDevice {
                id: txt_value(&found.txt, "id")
                    .unwrap_or(&found.name)
                    .to_owned(),
                name: txt_value(&found.txt, "fn")
                    .unwrap_or(&found.name)
                    .to_owned(),
                kind: Kind::Chromecast,
                address: found.address,
                port: found.port,
                raop_port: None,
                airplay_video: None,
                txt: found.txt,
            })
            .collect();
        devices.extend(self.airplay_devices());
        devices.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
        devices
    }

    /// The two records of one AirPlay receiver (RAOP and AirPlay) paired by MAC.
    fn airplay_devices(&self) -> Vec<CastDevice> {
        let mut order: Vec<String> = Vec::new();
        let mut pairs: HashMap<String, (Option<Found>, Option<Found>)> = HashMap::new();
        let singles = [(Service::Raop, true), (Service::AirPlay, false)];
        for (service, raop) in singles {
            for found in self.found(service) {
                let id = found
                    .mac
                    .clone()
                    .unwrap_or_else(|| format!("{}:{}", found.name.to_lowercase(), found.address));
                if !pairs.contains_key(&id) {
                    order.push(id.clone());
                }
                let slot = pairs.entry(id).or_default();
                if raop {
                    slot.0 = Some(found);
                } else {
                    slot.1 = Some(found);
                }
            }
        }
        order
            .into_iter()
            .filter_map(|id| {
                let (raop, airplay) = pairs.remove(&id)?;
                merge(id, raop, airplay)
            })
            .collect()
    }
}

/// One device from its RAOP and AirPlay records; `None` when it has neither.
fn merge(id: String, raop: Option<Found>, airplay: Option<Found>) -> Option<CastDevice> {
    let two = [raop.as_ref(), airplay.as_ref()]
        .into_iter()
        .flatten()
        .any(|f| airplay2(f.features));
    let airplay_video = airplay
        .as_ref()
        .map(|service| (service.address, service.port));
    let raop_port = raop.as_ref().map(|f| f.port);
    // The AirPlay record's name is the one the owner gave the receiver.
    let name = airplay.as_ref().or(raop.as_ref())?.name.clone();
    // AirPlay 2 plays through the AirPlay service, AirPlay 1 through RAOP.
    let (main, other) = match (two, raop, airplay) {
        (true, raop, Some(airplay)) => (airplay, raop),
        (_, Some(raop), airplay) => (raop, airplay),
        (_, None, Some(airplay)) => (airplay, None),
        (_, None, None) => return None,
    };
    let mut txt = main.txt.clone();
    if let Some(other) = &other {
        for (key, value) in &other.txt {
            if !txt.iter().any(|(k, _)| k == key) {
                txt.push((key.clone(), value.clone()));
            }
        }
    }
    Some(CastDevice {
        id,
        name,
        kind: if two { Kind::AirPlay2 } else { Kind::AirPlay1 },
        address: main.address,
        port: main.port,
        raop_port,
        airplay_video,
        txt,
    })
}

/// When the queries go out: at 0 s, 2 s and 4 s, then every 10 s.
pub fn query_due(sent: u32, elapsed: Duration) -> bool {
    let at = match sent {
        0 => 0,
        1 => 2,
        2 => 4,
        n => 4 + 10 * u64::from(n - 2),
    };
    elapsed >= Duration::from_secs(at)
}

/// The length of the prefix of the network `bind` is on, from the routing table text
/// (`/proc/net/route`: the on-link route with the longest mask that contains `bind`).
pub fn prefix_of(table: &str, bind: Ipv4Addr) -> Option<u8> {
    // The kernel writes each address as the number its bytes make on a little-endian machine.
    let hex = |text: &str| u32::from_str_radix(text, 16).ok().map(u32::swap_bytes);
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let columns: Vec<&str> = line.split_whitespace().collect();
            let (destination, gateway, mask) = (
                hex(columns.get(1)?)?,
                hex(columns.get(2)?)?,
                hex(columns.get(7)?)?,
            );
            let on_link = gateway == 0 && mask != 0;
            (on_link && u32::from(bind) & mask == destination & mask)
                .then(|| mask.count_ones() as u8)
        })
        .max()
}

/// The prefix length used when the routing table cannot say: a home network.
const DEFAULT_PREFIX: u8 = 24;

/// Whether `sender` is on the network of `bind` (`prefix` bits of address in common).
pub fn on_link(sender: Ipv4Addr, bind: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    u32::from(sender) & mask == u32::from(bind) & mask
}

/// An open scan: a socket on the Wi-Fi address and what it has heard.
pub struct Scanner {
    bind: Ipv4Addr,
    prefix: u8,
    socket: UdpSocket,
    directory: Directory,
    started: Instant,
    sent: u32,
}

impl Scanner {
    /// Open the socket on `bind`, the Wi-Fi interface's address (on Linux a multicast packet
    /// leaves by the interface of the address its socket is bound to).
    pub fn open(bind: Ipv4Addr, now: Instant) -> io::Result<Scanner> {
        let socket = UdpSocket::bind(SocketAddrV4::new(bind, 0))?;
        socket.set_multicast_ttl_v4(255)?;
        let prefix = std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|table| prefix_of(&table, bind))
            .unwrap_or(DEFAULT_PREFIX);
        Ok(Scanner {
            bind,
            prefix,
            socket,
            directory: Directory::default(),
            started: now,
            sent: 0,
        })
    }

    pub fn directory(&self) -> &Directory {
        &self.directory
    }

    fn send_query(&mut self) -> io::Result<()> {
        let mut questions: Vec<Question> = Service::ALL
            .into_iter()
            .map(|service| Question::ptr(service.name()))
            .collect();
        questions.extend(self.directory.follow_ups());
        let packet = query(&questions);
        // A failed send is not tried again at once: the next one is due on schedule.
        self.sent += 1;
        self.socket
            .send_to(&packet, SocketAddr::V4(SocketAddrV4::new(GROUP, PORT)))
            .map(|_| ())
    }

    /// Send the query that is due and listen for up to `listen`; whether the directory grew.
    /// A query that could not be sent is reported after the listening, which goes on.
    pub fn step(&mut self, now: Instant, listen: Duration) -> io::Result<bool> {
        let sending = if query_due(self.sent, now.saturating_duration_since(self.started)) {
            self.send_query()
        } else {
            Ok(())
        };
        let heard = self.listen(now + listen)?;
        sending.map(|()| heard)
    }

    fn listen(&mut self, end: Instant) -> io::Result<bool> {
        let mut changed = false;
        let mut buffer = vec![0u8; MAX_PACKET];
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(changed);
            }
            self.socket.set_read_timeout(Some(left))?;
            match self.socket.recv_from(&mut buffer) {
                Ok((length, from)) => {
                    // A response from outside the network of the Wi-Fi interface is not one.
                    let local = match from {
                        SocketAddr::V4(from) => on_link(*from.ip(), self.bind, self.prefix),
                        SocketAddr::V6(_) => false,
                    };
                    if !local {
                        continue;
                    }
                    if let Some(records) = buffer.get(..length).and_then(parse) {
                        changed |= self.directory.absorb(records);
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(changed);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A response packet writer that compresses names the way a responder does: a suffix
    /// written before is a pointer to it.
    #[derive(Default)]
    struct Packet {
        bytes: Vec<u8>,
        seen: HashMap<String, usize>,
        records: u16,
    }

    impl Packet {
        fn name(&mut self, name: &Name) {
            let labels = name.labels();
            for (i, label) in labels.iter().enumerate() {
                let rest = Name(labels[i..].to_vec()).key();
                if let Some(at) = self.seen.get(&rest) {
                    self.bytes
                        .extend_from_slice(&(0xC000 | *at as u16).to_be_bytes());
                    return;
                }
                self.seen.insert(rest, 12 + self.bytes.len());
                self.bytes.push(label.len() as u8);
                self.bytes.extend_from_slice(label.as_bytes());
            }
            self.bytes.push(0);
        }

        fn record(&mut self, name: &Name, kind: u16, ttl: u32, data: impl FnOnce(&mut Packet)) {
            self.name(name);
            self.bytes.extend_from_slice(&kind.to_be_bytes());
            self.bytes.extend_from_slice(&0x8001u16.to_be_bytes());
            self.bytes.extend_from_slice(&ttl.to_be_bytes());
            let length_at = self.bytes.len();
            self.bytes.extend_from_slice(&[0, 0]);
            data(self);
            let length = (self.bytes.len() - length_at - 2) as u16;
            self.bytes[length_at..length_at + 2].copy_from_slice(&length.to_be_bytes());
            self.records += 1;
        }

        fn ptr(&mut self, service: &str, instance: &Name) {
            self.record(&Name::dotted(service), TYPE_PTR, 4500, |p| p.name(instance));
        }

        fn srv(&mut self, instance: &Name, port: u16, host: &str) {
            self.record(instance, TYPE_SRV, 120, |p| {
                p.bytes.extend_from_slice(&[0, 0, 0, 0]);
                p.bytes.extend_from_slice(&port.to_be_bytes());
                p.name(&Name::dotted(host));
            });
        }

        fn txt(&mut self, instance: &Name, pairs: &[(&str, &str)]) {
            self.record(instance, TYPE_TXT, 4500, |p| {
                for (key, value) in pairs {
                    let text = format!("{key}={value}");
                    p.bytes.push(text.len() as u8);
                    p.bytes.extend_from_slice(text.as_bytes());
                }
            });
        }

        fn a(&mut self, host: &str, address: [u8; 4]) {
            self.record(&Name::dotted(host), TYPE_A, 120, |p| {
                p.bytes.extend_from_slice(&address);
            });
        }

        fn finish(self) -> Vec<u8> {
            let mut packet = vec![0, 0, 0x84, 0, 0, 0];
            packet.extend_from_slice(&self.records.to_be_bytes());
            packet.extend_from_slice(&[0; 4]);
            packet.extend_from_slice(&self.bytes);
            packet
        }
    }

    fn hear(directory: &mut Directory, packet: Vec<u8>) -> bool {
        parse(&packet).is_some_and(|records| directory.absorb(records))
    }

    /// Chromecast on a Bose speaker, as scanned on a real network.
    fn chromecast(directory: &mut Directory) {
        let instance = Name::instance_for_test(CAST_SERVICE, "Bose-Home-Speaker-500-9f2f28e1");
        let mut p = Packet::default();
        p.ptr(CAST_SERVICE, &instance);
        p.txt(
            &instance,
            &[
                ("id", "9f2f28e19435acffc57c72d6f8df8a9b"),
                ("md", "Bose Home Speaker 500"),
                ("fn", "Bedroom"),
                ("ca", "198660"),
            ],
        );
        p.srv(
            &instance,
            8009,
            "9f2f28e1-9435-acff-c57c-72d6f8df8a9b.local",
        );
        p.a("9f2f28e1-9435-acff-c57c-72d6f8df8a9b.local", [10, 0, 0, 98]);
        assert!(hear(directory, p.finish()));
    }

    /// shairport-sync / AirPort Express: RAOP only, no AirPlay 2 bits.
    fn airport(directory: &mut Directory) {
        let instance = Name::instance_for_test(RAOP_SERVICE, "5855CA1AE288@Kitchen AirPort");
        let mut p = Packet::default();
        p.ptr(RAOP_SERVICE, &instance);
        p.srv(&instance, 5000, "Kitchen-AirPort.local");
        p.txt(
            &instance,
            &[
                ("am", "AirPort10,115"),
                ("ft", "0x5A7FFFF7,0x1E"),
                ("cn", "0,1"),
            ],
        );
        p.a("Kitchen-AirPort.local", [10, 0, 0, 30]);
        assert!(hear(directory, p.finish()));
    }

    /// A HomePod: RAOP and AirPlay records of one MAC, the AirPlay one with the AirPlay 2 bits.
    fn homepod(directory: &mut Directory) {
        let raop = Name::instance_for_test(RAOP_SERVICE, "2811A5B364DF@Den");
        let airplay = Name::instance_for_test(AIRPLAY_SERVICE, "Den");
        let mut p = Packet::default();
        p.ptr(RAOP_SERVICE, &raop);
        p.srv(&raop, 7000, "Den.local");
        p.txt(
            &raop,
            &[("am", "AudioAccessory5,1"), ("ft", "0x4A7FCA00,0xBC354BD0")],
        );
        p.ptr(AIRPLAY_SERVICE, &airplay);
        p.srv(&airplay, 7001, "Den.local");
        p.txt(
            &airplay,
            &[
                ("deviceid", "28:11:A5:B3:64:DF"),
                ("features", "0x4A7FCA00,0xBC354BD0"),
                ("model", "AudioAccessory5,1"),
            ],
        );
        p.a("Den.local", [10, 0, 0, 40]);
        assert!(hear(directory, p.finish()));
    }

    impl Name {
        fn instance_for_test(service: &str, label: &str) -> Name {
            let mut labels = vec![label.to_owned()];
            labels.extend(Name::dotted(service).0);
            Name(labels)
        }
    }

    #[test]
    fn apple_tv_4k_advertises_both_video_routes_without_legacy_photos() {
        // tvOS 26.3, pyatv #2837. Replay both services through the DNS parser.
        let mut directory = Directory::default();
        let raop = Name::instance_for_test(RAOP_SERVICE, "2811A5B364DF@Den");
        let airplay = Name::instance_for_test(AIRPLAY_SERVICE, "Den");
        let flags = "0x4A7FDFD5,0x3C177FDE";
        let mut packet = Packet::default();
        packet.ptr(RAOP_SERVICE, &raop);
        packet.srv(&raop, 7000, "Den.local");
        packet.txt(&raop, &[("am", "AppleTV14,1"), ("ft", flags)]);
        packet.ptr(AIRPLAY_SERVICE, &airplay);
        packet.srv(&airplay, 7000, "Den.local");
        packet.txt(
            &airplay,
            &[
                ("deviceid", "28:11:A5:B3:64:DF"),
                ("features", flags),
                ("fex", "1d9/St5/Fzw4oY58"),
                ("model", "AppleTV14,1"),
                ("osvers", "26.3"),
            ],
        );
        packet.a("Den.local", [10, 0, 0, 40]);
        assert!(hear(&mut directory, packet.finish()));
        let devices = directory.devices();
        assert_eq!(devices.len(), 1);
        let tv = &devices[0];
        let hints = tv.video_hints();
        assert_eq!(hints.features, 0x3C17_7FDE_4A7F_DFD5);
        assert_eq!(hints.features & ((1 << 1) | (1 << 13)), 0);
        assert!(hints.apple_tv && tv.paired_video() && tv.can_show_video() && tv.can_show_photo());
    }

    #[test]
    fn video_targets_exclude_speakers_but_keep_unknown_receivers() {
        let mut directory = Directory::default();
        chromecast(&mut directory);
        let mut device = directory.devices().remove(0);
        for (value, expected) in [("4", false), ("32", false), ("5", true), ("?", true)] {
            device.txt = vec![("ca".into(), value.into())];
            assert_eq!(device.can_show_video(), expected);
        }
        device.kind = Kind::AirPlay2;
        device.txt = vec![("ft".into(), "0x200".into())];
        assert!(!device.can_show_video());
        device.kind = Kind::AirPlay1;
        assert!(!device.paired_video());
        device.txt.push(("features".into(), "0x200,0x20000".into()));
        device.txt.push(("deviceid".into(), "aabbccddeeff".into()));
        assert!(device.paired_video());
        assert_eq!(
            device.video_hints().device_id.as_deref(),
            Some("AA:BB:CC:DD:EE:FF")
        );
        assert_eq!(device.kind, Kind::AirPlay1);
        assert!(device.can_show_video());
        device.txt = vec![("features".into(), "0x201".into())];
        assert!(device.can_show_video());
        assert!(!device.can_show_photo());
        device.txt.push(("model".into(), "AppleTV14,1".into()));
        assert!(device.can_show_photo());
        device.txt[0].1 = "0x200".into();
        assert!(
            device.can_show_photo(),
            "Apple TV with sparse audio advertisement"
        );
        device.txt.pop();
        assert!(!device.can_show_photo(), "audio-only speaker");
        device.txt[0].1 = "0x200,0x20000".into();
        assert!(device.can_show_photo());
        device.txt = vec![("features".into(), "0x202".into())];
        assert!(device.can_show_photo());
        assert!(!device.can_show_video());
        device.txt.clear();
        assert!(device.can_show_video());
    }

    #[test]
    fn a_chromecast_takes_its_name_and_id_from_the_txt_record() {
        let mut directory = Directory::default();
        chromecast(&mut directory);
        let devices = directory.devices();
        assert_eq!(devices.len(), 1);
        let device = &devices[0];
        assert_eq!(device.name, "Bedroom");
        assert_eq!(device.id, "9f2f28e19435acffc57c72d6f8df8a9b");
        assert_eq!(device.kind, Kind::Chromecast);
        assert_eq!(
            (device.address, device.port),
            (Ipv4Addr::new(10, 0, 0, 98), 8009)
        );
        assert_eq!(txt_value(&device.txt, "md"), Some("Bose Home Speaker 500"));
    }

    #[test]
    fn a_raop_only_receiver_is_airplay_1_named_after_the_at_sign() {
        let mut directory = Directory::default();
        airport(&mut directory);
        let devices = directory.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Kitchen AirPort");
        assert_eq!(devices[0].id, "5855ca1ae288");
        assert_eq!(devices[0].kind, Kind::AirPlay1);
        assert_eq!((devices[0].port, devices[0].raop_port), (5000, Some(5000)));
    }

    #[test]
    fn the_raop_and_airplay_records_of_one_mac_are_one_device() {
        let mut directory = Directory::default();
        homepod(&mut directory);
        let devices = directory.devices();
        assert_eq!(devices.len(), 1);
        let device = &devices[0];
        assert_eq!(device.id, "2811a5b364df");
        assert_eq!(device.name, "Den");
        assert_eq!(device.kind, Kind::AirPlay2);
        // AirPlay 2 uses the AirPlay service; RAOP stays as the fallback.
        assert_eq!((device.port, device.raop_port), (7001, Some(7000)));
        assert_eq!(txt_value(&device.txt, "model"), Some("AudioAccessory5,1"));
        assert_eq!(txt_value(&device.txt, "am"), Some("AudioAccessory5,1"));
    }

    #[test]
    fn legacy_video_keeps_the_advertised_airplay_port_separate_from_audio() {
        let service = |port| Found {
            name: "TV".into(),
            mac: None,
            address: Ipv4Addr::LOCALHOST,
            port,
            txt: Vec::new(),
            features: 1,
        };
        let tv = merge("tv".into(), Some(service(5000)), Some(service(7002))).unwrap();
        assert_eq!(tv.kind, Kind::AirPlay1);
        assert_eq!(tv.port, 5000);
        assert_eq!(tv.airplay_video, Some((Ipv4Addr::LOCALHOST, 7002)));
        let mut video = service(7002);
        video.features = 1 << 49;
        video.txt.push(("features".into(), "0,20000".into()));
        let tv = merge("tv".into(), Some(service(5000)), Some(video)).unwrap();
        assert!(tv.paired_video());
        assert_eq!(tv.video_endpoint(), (Ipv4Addr::LOCALHOST, 7002));
        assert_eq!(tv.port, 5000);
    }

    #[test]
    fn airplay_2_is_read_from_bits_38_and_48_of_the_features() {
        assert_eq!(features("0x4A7FCA00,0xBC354BD0"), 0xBC35_4BD0_4A7F_CA00);
        assert!(airplay2(features("0x4A7FCA00,0xBC354BD0")));
        assert_eq!(extended_features("1d9/St5/Fzw4oY58"), 0x3C177FDE4A7FDFD5);
        assert_eq!(extended_features("AQI="), 0);
        // Bose and Mac features, as scanned: bit 38 alone, and 48 with 38.
        assert!(airplay2(features("0x445F8A00,0x1C340")));
        assert!(airplay2(features("0x4A7FCFD5,0x38174FDE")));
        // Only bit 48, only bit 38, neither.
        assert!(airplay2(1 << 48));
        assert!(airplay2(1 << 38));
        assert!(!airplay2(features("0x5A7FFFF7,0x1E")));
        assert!(!airplay2(features("0x5A7FFFF7")));
        assert!(!airplay2(features("")));
        assert!(!airplay2(features("garbage,0xzz")));
    }

    #[test]
    fn a_name_that_points_back_into_the_packet_is_followed() {
        // A hand-written answer: PTR `_raop._tcp.local` -> `Den._raop._tcp.local`, whose
        // service suffix is a pointer (0xC00C) to the question's name.
        let mut packet = vec![0, 0, 0x84, 0, 0, 1, 0, 1, 0, 0, 0, 0];
        for label in ["_raop", "_tcp", "local"] {
            packet.push(label.len() as u8);
            packet.extend_from_slice(label.as_bytes());
        }
        packet.extend_from_slice(&[0, 0, 12, 0, 1]);
        packet.extend_from_slice(&[0xC0, 12, 0, 12, 0, 1, 0, 0, 0x11, 0x94, 0, 6, 3]);
        packet.extend_from_slice(b"Den");
        packet.extend_from_slice(&[0xC0, 12]);
        let records = parse(&packet).expect("a response");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name.to_string(), "_raop._tcp.local");
        assert_eq!(records[0].ttl, 4500);
        let Data::Ptr(instance) = &records[0].data else {
            panic!("not a PTR");
        };
        assert_eq!(instance.to_string(), "Den._raop._tcp.local");
    }

    #[test]
    fn compressed_packets_round_trip_through_the_writer_and_the_parser() {
        let mut p = Packet::default();
        let instance = Name::instance_for_test(RAOP_SERVICE, "AA@Den");
        p.ptr(RAOP_SERVICE, &instance);
        p.srv(&instance, 7000, "Den.local");
        let packet = p.finish();
        // The second mention of `_raop._tcp.local` is a two-byte pointer.
        assert!(packet.windows(2).any(|w| w[0] == 0xC0));
        let records = parse(&packet).expect("a response");
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[1].data,
            Data::Srv {
                port: 7000,
                target: Name::dotted("Den.local")
            }
        );
    }

    #[test]
    fn garbage_packets_are_refused_without_a_panic() {
        // A pointer to itself, one forward, a cut-off record, a query, and noise.
        let looping = [
            0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0,
        ];
        assert!(parse(&looping).is_none());
        let forward = [0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0xC0, 40];
        assert!(parse(&forward).is_none());
        assert!(parse(&[0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 3, b'a']).is_none());
        assert!(parse(&query(&[Question::ptr(CAST_SERVICE)])).is_none());
        assert!(parse(&[]).is_none());
        let mut seed = 0x1234_5678u32;
        for length in 0..200 {
            let noise: Vec<u8> = (0..length)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            let _ = parse(&noise);
        }
    }

    #[test]
    fn the_query_asks_for_a_unicast_answer_of_each_service() {
        let packet = query(&[
            Question::ptr(CAST_SERVICE),
            Question::ptr(RAOP_SERVICE),
            Question::ptr(AIRPLAY_SERVICE),
        ]);
        assert_eq!(&packet[..4], &[0, 0, 0, 0]);
        assert_eq!(u16_at(&packet, 4), Some(3));
        let mut at = 12;
        for service in [CAST_SERVICE, RAOP_SERVICE, AIRPLAY_SERVICE] {
            let (name, next) = read_name(&packet, at).expect("a name");
            assert_eq!(name.to_string(), service);
            assert_eq!(u16_at(&packet, next), Some(TYPE_PTR));
            assert_eq!(u16_at(&packet, next + 2), Some(0x8001));
            at = next + 4;
        }
        assert_eq!(at, packet.len());
    }

    #[test]
    fn a_question_that_cannot_be_written_is_left_out() {
        let long = Question {
            name: Name(vec!["x".repeat(64)]),
            kind: TYPE_SRV,
        };
        let packet = query(&[long, Question::ptr(CAST_SERVICE)]);
        assert_eq!(u16_at(&packet, 4), Some(1));
    }

    #[test]
    fn follow_ups_ask_for_what_a_bare_answer_left_out() {
        let mut directory = Directory::default();
        let instance = Name::instance_for_test(CAST_SERVICE, "Cast-1");
        let mut p = Packet::default();
        p.ptr(CAST_SERVICE, &instance);
        assert!(hear(&mut directory, p.finish()));
        let kinds: Vec<u16> = directory.follow_ups().iter().map(|q| q.kind).collect();
        assert_eq!(kinds, [TYPE_SRV, TYPE_TXT]);
        let mut p = Packet::default();
        p.srv(&instance, 8009, "cast-1.local");
        p.txt(&instance, &[("fn", "Lounge")]);
        assert!(hear(&mut directory, p.finish()));
        let asked = directory.follow_ups();
        assert_eq!(asked.len(), 1);
        assert_eq!(
            (asked[0].name.to_string(), asked[0].kind),
            ("cast-1.local".into(), TYPE_A)
        );
        assert!(directory.devices().is_empty(), "no address yet");
        let mut p = Packet::default();
        p.a("cast-1.local", [10, 0, 0, 7]);
        assert!(hear(&mut directory, p.finish()));
        assert!(directory.follow_ups().is_empty());
        assert_eq!(directory.devices()[0].name, "Lounge");
    }

    #[test]
    fn hearing_the_same_thing_again_changes_nothing_and_a_goodbye_removes_it() {
        let mut directory = Directory::default();
        chromecast(&mut directory);
        let before = directory.devices();
        let instance = Name::instance_for_test(CAST_SERVICE, "Bose-Home-Speaker-500-9f2f28e1");
        let mut again = Packet::default();
        again.ptr(CAST_SERVICE, &instance);
        assert!(!hear(&mut directory, again.finish()));
        assert_eq!(directory.devices(), before);
        let mut goodbye = Packet::default();
        goodbye.record(&Name::dotted(CAST_SERVICE), TYPE_PTR, 0, |p| {
            p.name(&instance)
        });
        assert!(hear(&mut directory, goodbye.finish()));
        assert!(directory.devices().is_empty());
    }

    #[test]
    fn devices_of_every_kind_sort_by_name() {
        let mut directory = Directory::default();
        homepod(&mut directory);
        chromecast(&mut directory);
        airport(&mut directory);
        let devices = directory.devices();
        let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Bedroom", "Den", "Kitchen AirPort"]);
    }

    #[test]
    fn the_queries_go_at_0_2_and_4_seconds_then_every_10() {
        let due = |sent, s| query_due(sent, Duration::from_millis(s));
        assert!(due(0, 0));
        assert!(!due(1, 1_999));
        assert!(due(1, 2_000));
        assert!(!due(2, 3_999));
        assert!(due(2, 4_000));
        assert!(!due(3, 13_999));
        assert!(due(3, 14_000));
        assert!(!due(4, 23_999));
        assert!(due(4, 24_000));
    }

    #[test]
    fn a_scanner_hears_a_response_sent_to_its_socket() {
        let Ok(mut scanner) = Scanner::open(Ipv4Addr::LOCALHOST, Instant::now()) else {
            return;
        };
        let Ok(target) = scanner.socket.local_addr() else {
            return;
        };
        let mut p = Packet::default();
        let instance = Name::instance_for_test(CAST_SERVICE, "Cast-2");
        p.ptr(CAST_SERVICE, &instance);
        p.srv(&instance, 8009, "cast-2.local");
        p.txt(&instance, &[("fn", "Porch"), ("id", "abc")]);
        p.a("cast-2.local", [127, 0, 0, 1]);
        let Ok(sender) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
            return;
        };
        assert!(sender.send_to(&p.finish(), target).is_ok());
        // Sending the query to the group may fail without a multicast route; the answer
        // already waits in the socket.
        let _ = scanner.step(Instant::now(), Duration::from_millis(200));
        // Other receivers on the network may answer the query as well.
        let devices = scanner.directory().devices();
        assert!(devices.iter().any(|d| d.name == "Porch"));
    }

    #[test]
    fn only_the_records_that_answer_the_questions_are_kept() {
        let mut directory = Directory::default();
        // Records of names nobody asked about, and a pointer of a service we do not look for.
        for round in 0..20 {
            let mut stray_packet = Packet::default();
            for n in 0..20 {
                let stray = Name::instance_for_test(CAST_SERVICE, &format!("S-{round}-{n}"));
                stray_packet.srv(&stray, 1, &format!("s-{round}-{n}.local"));
                stray_packet.txt(&stray, &[("fn", "Stray")]);
                stray_packet.a(&format!("s-{round}-{n}.local"), [10, 0, 0, 1]);
            }
            assert!(!hear(&mut directory, stray_packet.finish()));
        }
        let mut p = Packet::default();
        let other = Name::instance_for_test("_http._tcp.local", "Printer");
        p.ptr("_http._tcp.local", &other);
        // The addresses come before the pointer in the packet: the order does not matter.
        let instance = Name::instance_for_test(CAST_SERVICE, "Cast-3");
        p.a("cast-3.local", [10, 0, 0, 3]);
        p.txt(&instance, &[("fn", "Den"), ("id", "def")]);
        p.srv(&instance, 8009, "cast-3.local");
        p.ptr(CAST_SERVICE, &instance);
        assert!(hear(&mut directory, p.finish()));
        assert!(directory.services.len() <= 1);
        assert!(directory.texts.len() <= 1);
        assert!(directory.addresses.len() <= 1);
        let devices = directory.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, "Den");
        // A goodbye takes its records along.
        let mut bye = Packet::default();
        bye.record(&Name::dotted(CAST_SERVICE), TYPE_PTR, 0, |q| {
            q.name(&instance)
        });
        assert!(hear(&mut directory, bye.finish()));
        assert!(directory.services.is_empty() && directory.addresses.is_empty());
    }

    #[test]
    fn a_sender_must_be_on_the_network_of_the_wi_fi_address() {
        let bind = Ipv4Addr::new(192, 168, 1, 20);
        assert!(on_link(Ipv4Addr::new(192, 168, 1, 77), bind, 24));
        assert!(!on_link(Ipv4Addr::new(192, 168, 2, 77), bind, 24));
        assert!(on_link(Ipv4Addr::new(192, 168, 2, 77), bind, 16));
        assert!(!on_link(Ipv4Addr::new(8, 8, 8, 8), bind, 24));
        assert!(on_link(Ipv4Addr::new(1, 2, 3, 4), bind, 0));
        let table =
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
            wlan0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
            wlan0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(prefix_of(table, bind), Some(24));
        assert_eq!(prefix_of(table, Ipv4Addr::new(10, 0, 0, 5)), None);
    }
}
