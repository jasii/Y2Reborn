//! Paired screen transport for a single selected image. No desktop capture,
//! movie queue, local HTTP service or continuous audio/video encoding.
use super::{
    bplist, call_plist, crypto, port_of, random_u32, record, start_session, Error, Keys, Timing,
    Value, VideoControl, AUDIO_FORMAT, CONNECT_TIME, FRAMES, SAMPLE_RATE,
};
use std::io::Write;
use std::net::{TcpStream, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LEAD_MS: u64 = 250;
const HEADER: usize = 128;

pub(super) struct Screen {
    id: i64,
    key: [u8; 32],
    control: Keys,
    counter: u64,
    last_time: u64,
    socket: Option<TcpStream>,
    audio: Option<UdpSocket>,
}

impl Screen {
    // Only derived session material survives authentication.
    pub(super) fn prepare(secret: &[u8]) -> Result<Self, String> {
        let id = i64::from_be_bytes(crypto::random_array()?) & i64::MAX;
        Ok(Self {
            id,
            key: crypto::derive_key(
                secret,
                &format!("DataStream-Salt{id}"),
                "DataStream-Output-Encryption-Key",
            )?,
            control: Keys::control(secret)?,
            counter: 0,
            last_time: 0,
            socket: None,
            audio: None,
        })
    }

    fn descriptor(&self) -> Value {
        let times = ["SubSu", "BePxT", "AfPxT", "BefEn", "EmEnc"]
            .map(|name| Value::dict(vec![("name", Value::text(name))]));
        Value::dict(vec![
            ("type", Value::Int(110)),
            ("streamConnectionID", Value::Int(self.id)),
            ("timestampInfo", Value::Array(times.into())),
            ("latencyMs", Value::Int(LEAD_MS as i64)),
            ("shk", Value::Data(self.control.write[..16].to_vec())),
            ("shiv", Value::Data(self.control.read[..16].to_vec())),
        ])
    }

    fn packet(&mut self, config: &[u8], size: (u32, u32), idr: &[u8]) -> Result<(), Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            + Duration::from_millis(LEAD_MS);
        // Mirroring uses Unix seconds in 32.32 format with negotiated NTP timing.
        let timestamp =
            (now.as_secs() << 32) | ((u64::from(now.subsec_nanos()) << 32) / 1_000_000_000);
        self.last_time = timestamp.max(self.last_time.saturating_add(1));
        let mut format = header(config.len(), 1, self.last_time);
        format[6..8].copy_from_slice(&[0x16, 1]);
        for offset in [16, 40, 56] {
            format[offset..offset + 4].copy_from_slice(&(size.0 as f32).to_le_bytes());
            format[offset + 4..offset + 8].copy_from_slice(&(size.1 as f32).to_le_bytes());
        }
        let mut frame = header(idr.len() + 16, 0, self.last_time);
        frame[5] = 0x10;
        let nonce = crypto::counter_nonce(self.counter);
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| Error::Protocol("Screen stream exhausted".into()))?;
        let sealed = crypto::seal(&self.key, &nonce, &frame, idr).map_err(Error::Protocol)?;
        let socket = self
            .socket
            .as_mut()
            .ok_or_else(|| Error::Protocol("Screen closed".into()))?;
        for part in [&format[..], config, &frame[..], &sealed] {
            socket.write_all(part)?;
        }
        Ok(())
    }
}

fn header(len: usize, kind: u8, timestamp: u64) -> [u8; HEADER] {
    let mut bytes = [0; HEADER];
    bytes[..4].copy_from_slice(&(len as u32).to_le_bytes());
    bytes[4] = kind;
    bytes[8..16].copy_from_slice(&timestamp.to_le_bytes());
    bytes
}

// tvOS negotiates the companion audio stream even for a silent screen.
// Reserve its control port without starting a player or sending audio.
fn companion(id: i64, port: u16, dynamic: bool) -> Result<Value, Error> {
    let mut fields = vec![
        ("type", Value::Int(96)),
        ("streamConnectionID", Value::Int(id)),
        ("ct", Value::Int(2)),
        ("spf", Value::Int(FRAMES as i64)),
        ("sr", Value::Int(i64::from(SAMPLE_RATE))),
        ("audioFormat", Value::Int(AUDIO_FORMAT)),
        ("audioMode", Value::text("default")),
        ("usingScreen", Value::Bool(true)),
        ("latencyMin", Value::Int(0)),
        ("latencyMax", Value::Int(i64::from(SAMPLE_RATE) / 4)),
        ("redundantAudio", Value::Int(2)),
        (
            "shk",
            Value::Data(crypto::random(32).map_err(Error::Protocol)?),
        ),
    ];
    let port = Value::Int(i64::from(port));
    if dynamic {
        fields.extend([
            ("isMedia", Value::Bool(false)),
            ("supportsDynamicStreamID", Value::Bool(true)),
            (
                "streamConnections",
                Value::dict(vec![
                    (
                        "streamConnectionTypeRTP",
                        Value::dict(vec![(
                            "streamConnectionKeyUseStreamEncryptionKey",
                            Value::Bool(true),
                        )]),
                    ),
                    (
                        "streamConnectionTypeRTCP",
                        Value::dict(vec![("streamConnectionKeyPort", port)]),
                    ),
                ]),
            ),
        ]);
    } else {
        fields.push(("controlPort", port));
    }
    Ok(Value::dict(fields))
}

fn streams(stream: Value) -> Value {
    Value::dict(vec![("streams", Value::Array(vec![stream]))])
}

impl VideoControl {
    pub(crate) fn mirroring(&self) -> bool {
        self.screen.socket.is_some()
    }

    fn start_screen(&mut self) -> Result<(), Error> {
        self.conn.client.watch_screen();
        let audio_id = i64::from(random_u32()?);
        let base = format!("rtsp://{}:{}", self.address, self.port);
        self.uri = format!("{base}/{audio_id}");
        let (ntp, skip_record) = start_session(
            &mut self.conn,
            self.address,
            Timing::Ntp,
            &self.keys,
            &self.uri,
            Some(&self.id),
        )?;
        self.ntp = ntp;
        let client = &mut self.conn.client;
        let start = |c: &mut super::Client| {
            record(
                c,
                &self.uri,
                vec![
                    ("Range", "npt=0-".into()),
                    ("RTP-Info", "seq=0;rtptime=0".into()),
                ],
            )
        };
        let delayed = if skip_record {
            false
        } else {
            match start(client) {
                Ok(()) => false,
                Err(Error::Refused { status: 455, .. }) => true,
                Err(e) => return Err(e),
            }
        };
        let audio = UdpSocket::bind((self.conn.local, 0))?;
        let port = audio.local_addr()?.port();
        let dynamic = self.info.has(59);
        let setup = |layout| companion(audio_id, port, layout).map(streams);
        match call_plist(client, "SETUP", &self.uri, &setup(dynamic)?) {
            Err(Error::Refused {
                status: 400 | 461 | 501,
                ..
            }) => {
                call_plist(client, "SETUP", &self.uri, &setup(!dynamic)?)?;
            }
            answer => {
                answer?;
            }
        }
        self.screen.audio = Some(audio);
        let uri = format!("{base}/{}", self.screen.id);
        let reply = call_plist(client, "SETUP", &uri, &streams(self.screen.descriptor()))?;
        if !client.has_events() {
            if let Some(events) = super::port_of(&reply, "eventPort") {
                super::open_events(client, self.address, events, &self.keys)?;
            }
        }
        let port = reply
            .get("streams")
            .and_then(Value::as_array)
            .and_then(|s| s.first())
            .and_then(|s| port_of(s, "dataPort"))
            .ok_or_else(|| Error::Protocol("Missing screen port".into()))?;
        let socket = TcpStream::connect_timeout(&(self.address, port).into(), CONNECT_TIME)?;
        socket.set_write_timeout(Some(CONNECT_TIME))?;
        socket.set_nodelay(true)?;
        if delayed {
            start(client)?;
        }
        self.screen.socket = Some(socket);
        Ok(())
    }

    pub(crate) fn send_screen(
        &mut self,
        config: &[u8],
        size: (u32, u32),
        idr: &[u8],
    ) -> Result<(), Error> {
        if !self.mirroring() {
            self.start_screen()?;
        }
        self.screen.packet(config, size, idr)?;
        self.feedback()
    }

    pub(crate) fn screen_heartbeat(&mut self, feedback: bool) -> Result<bool, Error> {
        let mut beat = header(0, 2, 0);
        beat[6] = 0x1e;
        let socket = self
            .screen
            .socket
            .as_mut()
            .ok_or_else(|| Error::Protocol("Screen closed".into()))?;
        socket.write_all(&beat)?;
        if feedback {
            self.feedback()?;
        }
        let mut refresh = false;
        // Drain at most one bounded event queue per heartbeat.
        for _ in 0..12 {
            let Some(data) = self.client().notification(Duration::ZERO) else {
                break;
            };
            if let Ok(event) = bplist::decode(&data) {
                refresh |= event.get("type").and_then(Value::as_str) == Some("forceKeyFrame");
            }
        }
        Ok(refresh)
    }
}
