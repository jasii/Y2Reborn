//! Quick Menu > Cast: finding the Chromecasts and AirPlay receivers while the Cast page is
//! open, the receiver the music goes to, and the last one used (`<root>/state/cast.json`).
//!
//! The scan runs on its own thread (`reborn_platform::cast_discovery`). The page starts it when
//! it opens and Wi-Fi is up, and stops it when the page closes or Wi-Fi goes; an answer to an
//! older scan than the newest is dropped. Choosing a receiver records it as
//! `AppModel::cast_target`; sending audio there comes with the steps after this one.
use crate::*;
use reborn_core::{CastDevice, CastKind, CastTarget};
use reborn_platform::cast_discovery::{self as discovery, Kind, Scanner};
use reborn_ui::{CastEntry, CastPhase, CastView};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender, TryRecvError};

/// Where the last-used receiver is kept, under the player's root.
pub(crate) const STATE_FILE: &str = "state/cast.json";

/// A scan that has found nothing after this long says so.
const NOTHING_AFTER: Duration = Duration::from_secs(6);

/// How long the worker listens between looks at its requests.
const LISTEN: Duration = Duration::from_millis(100);

/// How long a wanted scan that has no socket waits before it tries to open one again.
const RETRY_OPEN: Duration = Duration::from_secs(1);

/// What the worker is asked.
enum Request {
    /// Scan on the Wi-Fi address; answers carry `sequence`.
    Scan {
        sequence: u64,
    },
    Stop,
}

/// What the worker found, for the scan with the same `sequence`.
pub(crate) struct Reply {
    sequence: u64,
    answer: Answer,
}

enum Answer {
    /// Every receiver heard so far.
    Devices(Vec<discovery::CastDevice>),
    /// There is no address to scan from, or its socket would not open.
    Unavailable,
}

/// Scans for receivers on its own thread, one scan at a time.
struct Worker {
    requests: Receiver<Request>,
    replies: Sender<Reply>,
}

impl Worker {
    fn run(self) {
        let mut scan: Option<(u64, Scanner)> = None;
        // The scan the page wants; it has no scanner while Wi-Fi has no address or the socket
        // would not open, and the worker tries again until the page stops it.
        let mut wanted: Option<u64> = None;
        loop {
            let request = if scan.is_some() {
                match self.requests.try_recv() {
                    Ok(request) => Some(request),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else if wanted.is_some() {
                match self.requests.recv_timeout(RETRY_OPEN) {
                    Ok(request) => Some(request),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.requests.recv() {
                    Ok(request) => Some(request),
                    Err(_) => return,
                }
            };
            match request {
                Some(Request::Scan { sequence }) => {
                    wanted = Some(sequence);
                    scan = Self::open(sequence);
                    if scan.is_none() && self.say(sequence, Answer::Unavailable).is_err() {
                        return;
                    }
                }
                Some(Request::Stop) => {
                    wanted = None;
                    scan = None;
                }
                None => {
                    if let (None, Some(sequence)) = (&scan, wanted) {
                        scan = Self::open(sequence);
                    }
                }
            }
            let Some((sequence, scanner)) = &mut scan else {
                continue;
            };
            let sequence = *sequence;
            // A failed send or read is not told: the page reads "No devices found" by itself.
            let grew = scanner.step(Instant::now(), LISTEN).unwrap_or(false);
            if grew {
                let devices = scanner.directory().devices();
                if self.say(sequence, Answer::Devices(devices)).is_err() {
                    return;
                }
            }
        }
    }

    fn open(sequence: u64) -> Option<(u64, Scanner)> {
        let address = reborn_platform::share::own_address()?;
        Scanner::open(address, Instant::now())
            .ok()
            .map(|scanner| (sequence, scanner))
    }

    fn say(&self, sequence: u64, answer: Answer) -> Result<(), ()> {
        self.replies
            .send(Reply { sequence, answer })
            .map_err(|_| ())
    }
}

/// The saved file: the receiver last chosen.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    last: Option<CastDevice>,
    #[serde(default)]
    recent: Vec<String>,
}

impl Saved {
    fn load(path: &Path) -> Saved {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Written the way the session is: a flushed temporary, renamed over the file, the folder
    /// flushed, so a power cut leaves the old file or the new one.
    fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        reborn_core::atomic_write(path, &bytes)
    }
}

/// A scan that is running for the open page.
struct Scan {
    sequence: u64,
    started: Instant,
    // Display names only. Never use a previous scan's addresses for a new connection.
    previous: Vec<CastDevice>,
}

/// The receivers found, the last one chosen and the scan.
pub(crate) struct Cast {
    pub(crate) routes: crate::cast_play::Routes,
    path: PathBuf,
    requests: Option<Sender<Request>>,
    replies: Receiver<Reply>,
    sequence: u64,
    scan: Option<Scan>,
    found: Vec<discovery::CastDevice>,
    selected: Option<discovery::CastDevice>,
    network: Option<String>,
    unavailable: bool,
    last: Option<CastDevice>,
    recent: Vec<String>,
}

fn kind_of(kind: Kind) -> CastKind {
    match kind {
        Kind::Chromecast => CastKind::Chromecast,
        Kind::AirPlay1 => CastKind::AirPlay1,
        Kind::AirPlay2 => CastKind::AirPlay2,
    }
}

// One AirPlay receiver can announce RAOP before its AirPlay 2 record.
fn same_receiver(a: &discovery::CastDevice, b: &discovery::CastDevice) -> bool {
    a.id == b.id && (a.kind == Kind::Chromecast) == (b.kind == Kind::Chromecast)
}

fn device_of(found: &discovery::CastDevice) -> CastDevice {
    CastDevice {
        id: found.id.clone(),
        name: found.name.clone(),
        kind: kind_of(found.kind),
    }
}

/// What the Cast page shows: the last-used receiver first (greyed while the scan has not
/// seen it), then the others as found, and how the scan is going.
pub(crate) fn view(
    online: bool,
    scanning: Option<Duration>,
    found: &[discovery::CastDevice],
    last: Option<&CastDevice>,
) -> CastView {
    let mut devices: Vec<CastEntry> = Vec::new();
    if let Some(device) = last {
        let current = found.iter().find(|d| d.id == device.id).filter(|_| online);
        devices.push(CastEntry {
            device: current.map(device_of).unwrap_or_else(|| device.clone()),
            found: current.is_some(),
        });
    }
    for item in found {
        if last.is_some_and(|d| d.id == item.id) {
            continue;
        }
        devices.push(CastEntry {
            device: device_of(item),
            found: true,
        });
    }
    let phase = match scanning {
        _ if !online => CastPhase::Offline,
        Some(elapsed) if elapsed < NOTHING_AFTER => CastPhase::Searching,
        _ if devices.iter().any(|e| e.found) => CastPhase::Found,
        _ => CastPhase::Empty,
    };
    CastView { phase, devices }
}

impl Cast {
    pub(crate) fn load(root: &Path) -> Cast {
        let path = root.join(STATE_FILE);
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let requests = std::thread::Builder::new()
            .name("cast".into())
            .spawn(move || worker.run())
            .ok()
            .map(|_| requests);
        let saved = Saved::load(&path);
        Cast {
            last: saved.last,
            recent: saved.recent,
            path,
            requests,
            replies,
            sequence: 0,
            scan: None,
            found: Vec::new(),
            selected: None,
            network: None,
            routes: crate::cast_play::Routes::load(root),
            unavailable: false,
        }
    }

    /// Keep the selected address while a fresh scan is still collecting answers.
    fn receivers(&self) -> impl Iterator<Item = &discovery::CastDevice> {
        self.found.iter().chain(
            self.selected
                .iter()
                .filter(|selected| !self.found.iter().any(|d| same_receiver(d, selected))),
        )
    }

    fn address_of(&self, id: &str) -> Option<std::net::SocketAddr> {
        self.receivers()
            .find(|d| d.id == id && d.kind == Kind::Chromecast)
            .map(|d| crate::cast_play::socket_of(d.address, d.port))
    }

    /// The AirPlay receiver (1 or 2) the scan has seen: where to send, or what to tell the
    /// listener.
    pub(crate) fn found_airplay(&self, id: &str) -> Option<&discovery::CastDevice> {
        self.receivers()
            .find(|d| d.id == id && matches!(d.kind, Kind::AirPlay1 | Kind::AirPlay2))
    }

    pub(crate) fn receiver_for(&self, target: &str) -> Option<&discovery::CastDevice> {
        if let Some(id) = target.strip_prefix("cc:") {
            self.found_chromecast(id)
        } else {
            self.found_airplay(target.strip_prefix("ap:")?)
        }
    }

    /// A pending video selection takes priority over a previous transport still closing.
    /// A native Plex or Jellyfin client has no corresponding system audio output.
    pub(crate) fn audio_receiver_for(
        &self,
        pending: Option<&CastDevice>,
        active: Option<&str>,
    ) -> Result<Option<CastDevice>, String> {
        let receiver = if let Some(device) = pending {
            match device.kind {
                CastKind::Chromecast => self.found_chromecast(&device.id),
                CastKind::AirPlay1 | CastKind::AirPlay2 => self.found_airplay(&device.id),
            }
        } else if let Some(id) = active.filter(|id| id.starts_with("cc:") || id.starts_with("ap:"))
        {
            self.receiver_for(id)
        } else {
            return Ok(None);
        };
        receiver
            .map(|d| Some(device_of(d)))
            .ok_or_else(|| "Receiver unavailable. Choose This Player or scan again".into())
    }

    pub(crate) fn chromecasts(&self) -> Vec<discovery::CastDevice> {
        self.receivers()
            .filter(|d| d.kind == Kind::Chromecast)
            .cloned()
            .collect()
    }

    pub(crate) fn found_chromecast(&self, id: &str) -> Option<&discovery::CastDevice> {
        self.receivers()
            .find(|d| d.id == id && d.kind == Kind::Chromecast)
    }

    pub(crate) fn airplays(&self) -> Vec<discovery::CastDevice> {
        self.receivers()
            .filter(|d| matches!(d.kind, Kind::AirPlay1 | Kind::AirPlay2))
            .cloned()
            .collect()
    }

    /// `device` is the one last used: listed first from now on, and again after a restart.
    fn remember(&mut self, device: &CastDevice) -> std::io::Result<()> {
        self.last = Some(device.clone());
        Saved {
            last: self.last.clone(),
            recent: self.recent.clone(),
        }
        .save(&self.path)
    }

    // Only successful playback changes the protocol preference. A cancelled PIN
    // or a failed launch can still put a device first in the discovery list.
    pub(crate) fn played(&mut self, device: &CastDevice) {
        if self.recent.first() == Some(&device.id) {
            return;
        }
        self.recent.retain(|id| *id != device.id);
        self.recent.insert(0, device.id.clone());
        self.recent.truncate(64);
        let _ = self.remember(device);
    }

    fn endpoints(&self) -> Vec<reborn_ui::CastEndpoint> {
        self.found
            .iter()
            .map(|d| {
                // Avoid merging a Cast group or multiple virtual receivers at one host.
                let mut same = self
                    .found
                    .iter()
                    .filter(|other| other.address == d.address && other.id != d.id);
                let peer = same.next().filter(|other| {
                    same.next().is_none()
                        && (other.kind == Kind::Chromecast) != (d.kind == Kind::Chromecast)
                });
                let rank = |id: &str| {
                    self.recent
                        .iter()
                        .position(|s| s == id)
                        .unwrap_or(usize::MAX)
                };
                let preferred = peer.is_none_or(|other| {
                    rank(&d.id) < rank(&other.id)
                        || (rank(&d.id) == rank(&other.id) && d.kind == Kind::Chromecast)
                });
                reborn_ui::CastEndpoint {
                    id: d.id.clone(),
                    address: d.address,
                    peer: peer.map(|p| p.id.clone()),
                    cc_photos: (d.kind == Kind::Chromecast && d.can_show_photo())
                        .then(|| self.routes.cc_label(&d.id)),
                    photo_mode: (d.kind != Kind::Chromecast && d.can_show_photo())
                        .then(|| self.routes.photo_label(&d.id)),
                    preferred,
                }
            })
            .collect()
    }

    fn send(&mut self, request: Request) {
        if self
            .requests
            .as_ref()
            .is_some_and(|requests| requests.send(request).is_err())
        {
            self.requests = None;
        }
    }

    fn refresh(&mut self) {
        self.sequence += 1;
        let mut previous: Vec<_> = self.found.iter().map(device_of).collect();
        if let Some(scan) = self
            .scan
            .take()
            .filter(|s| s.started.elapsed() < NOTHING_AFTER)
        {
            for device in scan.previous {
                if !previous.iter().any(|d| d.id == device.id) {
                    previous.push(device);
                }
            }
        }
        self.found.clear();
        self.unavailable = false;
        self.scan = Some(Scan {
            sequence: self.sequence,
            started: Instant::now(),
            previous,
        });
        self.send(Request::Scan {
            sequence: self.sequence,
        });
    }

    /// Start or stop the scan to match whether the page wants one.
    fn follow(&mut self, wanted: bool) {
        match (wanted, self.scan.is_some()) {
            (true, false) => self.refresh(),
            (false, true) => {
                self.scan = None;
                self.send(Request::Stop);
            }
            _ => {}
        }
    }

    /// Take the worker's answers; those of an older scan than the one running are dropped.
    fn collect(&mut self) -> bool {
        let mut changed = false;
        let current = self.scan.as_ref().map(|scan| scan.sequence);
        while let Ok(reply) = self.replies.try_recv() {
            if Some(reply.sequence) != current {
                continue;
            }
            changed = true;
            match reply.answer {
                Answer::Devices(devices) => {
                    if let Some(selected) = &mut self.selected {
                        if let Some(updated) = devices.iter().find(|d| same_receiver(d, selected)) {
                            *selected = updated.clone();
                        }
                    }
                    self.found = devices;
                    self.unavailable = false;
                }
                Answer::Unavailable => self.unavailable = true,
            }
        }
        changed
    }
}

impl Runtime {
    /// The receiver to send to, from the scan; or the sentence for a receiver that cannot be.
    fn airplay_target(
        &self,
        device: &CastDevice,
    ) -> Result<(CastDevice, crate::airplay::Receiver), &'static str> {
        let found = self
            .cast
            .found_airplay(&device.id)
            .ok_or("That receiver is not on the network")?;
        let target = crate::airplay::target_of(found, self.model.settings.volume)?;
        Ok((device.clone(), target))
    }

    pub(crate) fn refresh_cast(&mut self) {
        if self.model.screen == Screen::Cast && self.ui.online() {
            self.cast.refresh();
            self.cast_tick();
            self.ui.flash("Searching for devices…");
            self.dirty.mark_render();
        }
    }

    /// Once per tick: the scan follows the page and Wi-Fi, and the page reads what it found.
    pub(crate) fn cast_tick(&mut self) {
        let online = matches!(
            self.ui.wifi.status,
            WifiStatus::Connected(_) | WifiStatus::NoInternet(_)
        );
        self.release_offline_cast(false);
        let network = self.ui.wifi.status.network().filter(|_| online);
        if self.cast.network.as_deref() != network {
            let next_network = network.map(str::to_owned);
            if self.immich.casting() {
                self.immich_stop_slideshow();
                self.ui.flash("Immich cast ended. Wi-Fi changed.");
                self.dirty.mark_both();
            }
            self.cast.follow(false);
            self.cast.network = next_network;
            self.reset_cast_routes();
            self.cast.selected = None;
            self.cast.found.clear();
            self.ui.video_output = None;
        }
        // Discovery is only for the visible picker. The active session owns
        // its receiver and performs its own recovery while the display is off.
        let wanted = online
            && !self.model.screen_off
            && matches!(
                self.model.screen,
                Screen::Cast
                    | Screen::JellyfinTargets
                    | Screen::PlexTargets
                    | Screen::ImmichTargets
            );
        self.cast.follow(wanted);
        let discovered = self.cast.collect();
        self.cast_route_tick();
        if !self.ui.cast_video.active
            && self.model.playback == PlaybackState::Playing
            && (self.casting() || self.airplay.streaming())
        {
            if let Some(device) = self.model.cast_target.device() {
                self.cast.played(device);
            }
        }
        if self.model.screen_off && self.cast.scan.is_none() {
            return;
        }
        if !online {
            // Receivers heard on a network the player has left cannot be reached.
            self.cast.found.clear();
        }
        let scanning = self.cast.scan.as_ref().map(|scan| scan.started.elapsed());
        // Nothing to look with counts as a scan that found nothing, at once.
        let scanning = scanning.map(|elapsed| {
            if self.cast.unavailable {
                NOTHING_AFTER
            } else {
                elapsed
            }
        });
        let mut view = view(online, scanning, &self.cast.found, self.cast.last.as_ref());
        if view.phase == CastPhase::Searching {
            if let Some(scan) = &self.cast.scan {
                for device in &scan.previous {
                    if !view
                        .devices
                        .iter()
                        .any(|entry| entry.device.id == device.id)
                    {
                        view.devices.push(CastEntry {
                            device: device.clone(),
                            found: false,
                        });
                    }
                }
            }
        }
        if !discovered
            && view == self.ui.cast
            && self.cast.recent.first().is_none_or(|id| {
                !self
                    .ui
                    .cast_endpoints
                    .iter()
                    .any(|ep| ep.id == *id && !ep.preferred)
            })
        {
            return;
        }
        let endpoints = self.cast.endpoints();
        if view != self.ui.cast || endpoints != self.ui.cast_endpoints {
            self.ui
                .update_cast_endpoints(&mut self.model, view, endpoints);
            self.dirty.mark_render();
        }
    }

    /// A selection lives only on this network. The saved name alone never routes audio.
    fn select_receiver(&mut self, device: Option<&CastDevice>) {
        let selected = device.and_then(|device| {
            self.cast
                .receivers()
                .find(|d| d.id == device.id && kind_of(d.kind) == device.kind)
                .cloned()
        });
        self.ui.sync_cast_target(device.filter(|_| {
            selected
                .as_ref()
                .is_some_and(discovery::CastDevice::can_show_video)
        }));
        if let Some(screen) = selected
            .as_ref()
            .filter(|d| d.can_show_photo() && !d.can_show_video())
        {
            self.ui.immich.target = self
                .airplay_screens(true)
                .into_iter()
                .find(|t| t.id == format!("ap:{}", screen.id));
        }
        self.cast.selected = selected;
        if let Some(device) = device.filter(|d| self.cast.last.as_ref() != Some(*d)) {
            if let Err(error) = self.cast.remember(device) {
                self.log.emit(
                    Level::Warn,
                    "cast",
                    "cast_state_not_saved",
                    &error.to_string(),
                    None,
                    json!({}),
                );
            }
        }
    }

    pub(crate) fn select_video_output(&mut self, receiver: &discovery::CastDevice) {
        let device = device_of(receiver);
        self.select_receiver(Some(&device));
        self.ui.video_output = Some(device);
    }

    /// Cast > a receiver or This Player: that is where the music goes now. A receiver is
    /// remembered as the last used.
    pub(crate) fn set_cast_target(&mut self, target: CastTarget) {
        self.route_audio(target, false);
    }

    /// During a handoff, load() owns the next Chromecast or AirPlay start.
    pub(crate) fn route_audio(&mut self, target: CastTarget, loading: bool) {
        let chromecast = match &target {
            CastTarget::Chromecast(device) => Some(device.clone()),
            CastTarget::ThisPlayer | CastTarget::AirPlay1(_) | CastTarget::AirPlay2(_) => None,
        };
        let address = chromecast
            .as_ref()
            .and_then(|device| self.cast.address_of(&device.id));
        if chromecast.is_some() && address.is_none() {
            self.ui.flash("That receiver is not on the network");
            self.dirty.mark_render();
            return;
        }
        let airplay = match &target {
            CastTarget::AirPlay1(device) | CastTarget::AirPlay2(device) => {
                match self.airplay_target(device) {
                    Ok(airplay) => Some(airplay),
                    Err(words) => {
                        self.ui.flash(words);
                        self.dirty.mark_render();
                        return;
                    }
                }
            }
            CastTarget::ThisPlayer | CastTarget::Chromecast(_) => None,
        };
        let next_cc = match &target {
            CastTarget::Chromecast(device) => Some(format!("cc:{}", device.id)),
            _ => None,
        };
        self.stop_other_casts_for(crate::video_cast::CastOwner::Music, next_cc.as_deref());
        self.ui.video_output = None;
        self.select_receiver(target.device());
        if self.model.cast_target == target && (self.casting() || self.airplay.id().is_some()) {
            return;
        }
        let resume = self.cast_stop();
        if let Some((device, receiver)) = airplay {
            if let Some(resume) = &resume {
                self.model.position_ms = resume.position_ms;
            }
            if let Err(error) =
                self.with_model_action(|rt| rt.airplay_begin(device, receiver, loading))
            {
                self.fail("cast", error);
                if let Err(error) = self.airplay_leave() {
                    self.fail("cast", error);
                }
                // The rollback of the failed switch may bring back the target of before, and
                // a receiver that was left is gone: the music is on This Player, paused.
                self.model.cast_target = CastTarget::ThisPlayer;
                if let Some(resume) = resume {
                    self.cast_resume_local(crate::cast_play::Resume {
                        position_ms: resume.position_ms,
                        playing: false,
                    });
                }
            }
            self.dirty.mark_both();
            return;
        }
        // Leaving an AirPlay receiver: the output goes back to what it was.
        if let Err(error) = self.airplay_leave() {
            self.fail("cast", error);
        }
        self.model.cast_target = target;
        match (chromecast, address) {
            (Some(device), Some(address)) => self.cast_start(device, address, resume, loading),
            _ => {
                if let Some(resume) = resume {
                    self.cast_resume_local(resume);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn found(id: &str, name: &str, kind: Kind) -> discovery::CastDevice {
        discovery::CastDevice {
            id: id.into(),
            name: name.into(),
            kind,
            address: Ipv4Addr::new(10, 0, 0, 9),
            port: 7000,
            raop_port: None,
            airplay_video: None,
            txt: Vec::new(),
        }
    }

    fn remembered(id: &str, name: &str, kind: CastKind) -> CastDevice {
        CastDevice {
            id: id.into(),
            name: name.into(),
            kind,
        }
    }

    fn ids(view: &CastView) -> Vec<(&str, bool)> {
        view.devices
            .iter()
            .map(|e| (e.device.id.as_str(), e.found))
            .collect()
    }

    #[test]
    fn the_page_says_searching_then_nothing_found_after_six_seconds() {
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(view(true, secs(0), &[], None).phase, CastPhase::Searching);
        assert_eq!(view(true, secs(5), &[], None).phase, CastPhase::Searching);
        assert_eq!(view(true, secs(6), &[], None).phase, CastPhase::Empty);
        assert_eq!(view(true, None, &[], None).phase, CastPhase::Empty);
    }

    #[test]
    fn without_wi_fi_the_page_says_so_and_greys_the_remembered_receiver() {
        let last = remembered("a", "Den", CastKind::AirPlay2);
        let list = [found("a", "Den", Kind::AirPlay2)];
        let page = view(false, None, &list, Some(&last));
        assert_eq!(page.phase, CastPhase::Offline);
        assert_eq!(ids(&page), [("a", false)]);
    }

    #[test]
    fn the_last_used_receiver_is_listed_first_and_greyed_until_it_is_found() {
        let last = remembered("z", "Zed", CastKind::Chromecast);
        let list = [found("a", "Den", Kind::AirPlay1)];
        let secs = Some(Duration::from_secs(1));
        let page = view(true, secs, &list, Some(&last));
        assert_eq!(ids(&page), [("z", false), ("a", true)]);
        assert_eq!(page.phase, CastPhase::Searching);
        assert_eq!(
            view(true, Some(NOTHING_AFTER), &list, Some(&last)).phase,
            CastPhase::Found
        );
        // Seen: first, once, and with the name it has now.
        let list = [
            found("a", "Den", Kind::AirPlay1),
            found("z", "Zed Room", Kind::Chromecast),
        ];
        let page = view(true, secs, &list, Some(&last));
        assert_eq!(ids(&page), [("z", true), ("a", true)]);
        assert_eq!(page.devices[0].device.name, "Zed Room");
        // Only the remembered one, not seen: still searching, nothing to choose.
        let page = view(true, secs, &[], Some(&last));
        assert_eq!(page.phase, CastPhase::Searching);
        let page = view(true, Some(NOTHING_AFTER), &[], Some(&last));
        assert_eq!(
            (page.phase, ids(&page)),
            (CastPhase::Empty, vec![("z", false)])
        );
    }

    #[test]
    fn the_kinds_map_one_to_one() {
        assert_eq!(kind_of(Kind::Chromecast), CastKind::Chromecast);
        assert_eq!(kind_of(Kind::AirPlay1), CastKind::AirPlay1);
        assert_eq!(kind_of(Kind::AirPlay2), CastKind::AirPlay2);
    }

    /// A `Cast` with no worker behind it; the tests give it the channels they need.
    fn cast_in(dir: &Path) -> Cast {
        let (_, replies) = channel::<Reply>();
        Cast {
            path: dir.join(STATE_FILE),
            requests: None,
            replies,
            sequence: 0,
            scan: None,
            found: Vec::new(),
            selected: None,
            network: None,
            routes: Default::default(),
            unavailable: false,
            last: None,
            recent: Vec::new(),
        }
    }

    #[test]
    fn the_selected_receiver_survives_a_scan_and_yields_to_a_new_address() {
        let mut cast = cast_in(Path::new("."));
        let mut device = found("a", "Den", Kind::Chromecast);
        cast.selected = Some(device.clone());
        cast.follow(true);
        assert!(cast.receiver_for("ap:a").is_none());
        assert_eq!(cast.receiver_for("cc:a"), Some(&device));
        device.address = Ipv4Addr::new(10, 1, 2, 3);
        cast.found.push(device.clone());
        assert_eq!(cast.chromecasts(), vec![device]);
    }

    #[test]
    fn handoff_uses_the_current_selection_and_never_guesses_a_missing_receiver() {
        let mut cast = cast_in(Path::new("."));
        let receiver = found("a", "Den", Kind::AirPlay2);
        let requested = remembered("a", "Den", CastKind::AirPlay1);
        cast.selected = Some(receiver.clone());
        assert_eq!(
            cast.audio_receiver_for(Some(&requested), Some("cc:old")),
            Ok(Some(device_of(&receiver)))
        );
        assert_eq!(
            cast.audio_receiver_for(None, Some("native-client")),
            Ok(None)
        );
        cast.selected = None;
        assert!(cast.audio_receiver_for(Some(&requested), None).is_err());
        assert!(cast.audio_receiver_for(None, Some("ap:a")).is_err());
    }

    #[test]
    fn an_answer_to_an_older_scan_is_dropped() {
        let dir = std::env::temp_dir().join(format!("reborn-cast-{}", std::process::id()));
        let (replies_tx, replies) = channel();
        let mut cast = cast_in(&dir);
        cast.replies = replies;
        cast.follow(true);
        assert_eq!(cast.sequence, 1);
        let mine = vec![found("a", "Den", Kind::AirPlay1)];
        let said = |sequence, devices| Reply {
            sequence,
            answer: Answer::Devices(devices),
        };
        // The page closed and opened again: scan 2 is the one wanted.
        cast.follow(false);
        cast.follow(true);
        assert_eq!(cast.sequence, 2);
        assert!(replies_tx.send(said(1, mine.clone())).is_ok());
        assert!(!cast.collect(), "scan 1 is over");
        assert!(cast.found.is_empty());
        assert!(replies_tx.send(said(2, mine)).is_ok());
        assert!(cast.collect());
        assert_eq!(cast.found.len(), 1);
        // Closed: nothing is taken any more.
        cast.follow(false);
        assert!(replies_tx.send(said(2, Vec::new())).is_ok());
        assert!(!cast.collect());
        assert_eq!(cast.found.len(), 1);
    }

    #[test]
    fn devices_after_an_unavailable_scan_clear_it() {
        let dir = std::env::temp_dir().join(format!("reborn-cast-retry-{}", std::process::id()));
        let (replies_tx, replies) = channel();
        let mut cast = cast_in(&dir);
        cast.replies = replies;
        cast.follow(true);
        let said = |answer| Reply {
            sequence: 1,
            answer,
        };
        assert!(replies_tx.send(said(Answer::Unavailable)).is_ok());
        assert!(cast.collect());
        assert!(cast.unavailable);
        // The worker opened its socket on a retry and heard a receiver.
        let heard = vec![found("a", "Den", Kind::AirPlay1)];
        assert!(replies_tx.send(said(Answer::Devices(heard))).is_ok());
        assert!(cast.collect());
        assert!(!cast.unavailable);
        assert_eq!(cast.found.len(), 1);
    }

    #[test]
    fn refresh_retains_names_but_rejects_addresses_from_the_previous_scan() {
        let mut cast = cast_in(&std::env::temp_dir());
        let (tx, replies) = channel();
        cast.replies = replies;
        cast.follow(true);
        let tv = found("a", "Den", Kind::AirPlay2);
        cast.found.push(tv.clone());
        cast.refresh();
        let scan = cast.scan.as_ref().unwrap();
        assert_eq!(scan.previous[0].name, "Den");
        assert_eq!(scan.sequence, 2);
        tx.send(Reply {
            sequence: 1,
            answer: Answer::Devices(vec![tv.clone()]),
        })
        .unwrap();
        assert!(!cast.collect());
        assert!(cast.found_airplay("a").is_none());
        tx.send(Reply {
            sequence: 2,
            answer: Answer::Devices(vec![tv]),
        })
        .unwrap();
        assert!(cast.collect());
        assert!(cast.found_airplay("a").is_some());
    }

    #[test]
    fn a_new_scan_starts_from_nothing_and_asks_the_worker() {
        let dir = std::env::temp_dir().join(format!("reborn-cast-ask-{}", std::process::id()));
        let (requests, queue) = channel::<Request>();
        let mut cast = cast_in(&dir);
        cast.requests = Some(requests);
        cast.found = vec![found("a", "Den", Kind::AirPlay1)];
        cast.follow(true);
        assert!(cast.found.is_empty());
        assert!(matches!(
            queue.try_recv(),
            Ok(Request::Scan { sequence: 1 })
        ));
        cast.follow(true);
        assert!(queue.try_recv().is_err(), "one scan at a time");
        cast.follow(false);
        assert!(matches!(queue.try_recv(), Ok(Request::Stop)));
    }

    #[test]
    fn protocols_pair_by_address_and_remember_success_across_other_selections() {
        let dir = std::env::temp_dir().join(format!("reborn-pairs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut cast = cast_in(&dir);
        cast.found = vec![
            found("a", "LG", Kind::AirPlay2),
            found("b", "Living Room", Kind::Chromecast),
        ];
        let endpoints = cast.endpoints();
        assert_eq!(endpoints[0].peer.as_deref(), Some("b"));
        assert!(endpoints[1].preferred);
        cast.played(&remembered("a", "LG", CastKind::AirPlay2));
        cast.played(&remembered("z", "Kitchen", CastKind::Chromecast));
        cast.remember(&remembered("b", "LG", CastKind::Chromecast))
            .unwrap();
        cast.recent = Saved::load(&cast.path).recent;
        assert!(cast.endpoints()[0].preferred);
        cast.found.push(found("c", "LG", Kind::Chromecast));
        assert!(cast.endpoints().iter().all(|e| e.peer.is_none()));
        cast.found.pop();
        cast.found[1].address = Ipv4Addr::new(10, 5, 6, 7);
        cast.found[1].name = "LG".into();
        assert!(cast.endpoints().iter().all(|e| e.peer.is_none()));
        let _ = fs::remove_file(&cast.path);
        let _ = fs::remove_dir(dir);
    }
    #[test]
    fn the_last_receiver_is_saved_and_read_back() {
        let dir = std::env::temp_dir().join(format!("reborn-cast-save-{}", std::process::id()));
        let path = dir.join(STATE_FILE);
        let device = remembered("a", "Den", CastKind::AirPlay2);
        let mut cast = cast_in(&dir);
        assert!(cast.remember(&device).is_ok());
        assert_eq!(cast.last, Some(device.clone()));
        assert_eq!(Saved::load(&path).last, Some(device));
        assert!(!path.with_extension("json.tmp").exists());
        // A file that is not ours reads as nothing remembered.
        assert!(fs::write(&path, b"{not json").is_ok());
        assert_eq!(Saved::load(&path).last, None);
        assert_eq!(Saved::load(&dir.join("missing.json")).last, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_worker_scans_from_a_request_and_stops_when_its_owner_goes() {
        let (requests, queue) = channel::<Request>();
        let (replies_tx, replies) = channel();
        let worker = Worker {
            requests: queue,
            replies: replies_tx,
        };
        let thread = std::thread::spawn(move || worker.run());
        assert!(requests.send(Request::Scan { sequence: 7 }).is_ok());
        // Without a network the scan may not open; either way the worker answers or listens
        // and goes when its owner does.
        std::thread::sleep(Duration::from_millis(300));
        for reply in replies.try_iter() {
            assert_eq!(reply.sequence, 7);
        }
        assert!(requests.send(Request::Stop).is_ok());
        drop(requests);
        assert!(thread.join().is_ok());
    }
}
