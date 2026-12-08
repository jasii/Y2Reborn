//! The pairings kept between sessions: `<root>/state/airplay-pairings.json`, mode 0600, one
//! entry per receiver keyed by its device id. The file holds our private keys.

use super::pairing::Pairing;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where the file is, under the player's root.
pub const FILE: &str = "state/airplay-pairings.json";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// A pairing as the file holds it.
#[derive(Serialize, Deserialize)]
struct Entry {
    identifier: String,
    seed: String,
    accessory_public: String,
    accessory_id: String,
}

impl Entry {
    fn of(pairing: &Pairing) -> Entry {
        Entry {
            identifier: pairing.identifier.clone(),
            seed: hex(&pairing.seed),
            accessory_public: hex(&pairing.accessory_public),
            accessory_id: hex(&pairing.accessory_id),
        }
    }

    fn pairing(&self) -> Option<Pairing> {
        Some(Pairing {
            identifier: self.identifier.clone(),
            seed: <[u8; 32]>::try_from(unhex(&self.seed)?).ok()?,
            accessory_public: <[u8; 32]>::try_from(unhex(&self.accessory_public)?).ok()?,
            accessory_id: unhex(&self.accessory_id)?,
        })
    }
}

/// The file. An entry that cannot be read (written by a newer player, or damaged) stays a plain
/// value, so a save writes it back as it was.
#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    devices: BTreeMap<String, serde_json::Value>,
}

/// The pairings of this player.
#[derive(Clone, PartialEq, Eq)]
pub struct Store {
    path: PathBuf,
    devices: BTreeMap<String, Pairing>,
    /// The entries of the file that are not pairings this player can read, kept verbatim.
    unread: BTreeMap<String, serde_json::Value>,
}

/// The keys are left out of a log or a panic message: only the ids are shown.
impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("devices", &self.devices.keys().collect::<Vec<_>>())
            .field("unread", &self.unread.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Store {
    /// The pairings under `root`; a missing or damaged file is no pairings.
    pub fn load(root: &Path) -> Store {
        Store::at(root.join(FILE))
    }

    pub fn at(path: PathBuf) -> Store {
        let file: File = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut devices = BTreeMap::new();
        let mut unread = BTreeMap::new();
        for (id, value) in file.devices {
            let pairing = serde_json::from_value::<Entry>(value.clone())
                .ok()
                .and_then(|entry| entry.pairing());
            match pairing {
                Some(pairing) => {
                    devices.insert(id, pairing);
                }
                None => {
                    unread.insert(id, value);
                }
            }
        }
        Store {
            path,
            devices,
            unread,
        }
    }

    /// The pairing with the receiver `id`.
    pub fn get(&self, id: &str) -> Option<&Pairing> {
        self.devices.get(id)
    }

    /// Keep `pairing` for `id` (replacing one) without writing the file ([`Store::save`]).
    pub fn put(&mut self, id: &str, pairing: Pairing) {
        self.unread.remove(id);
        self.devices.insert(id.to_owned(), pairing);
    }

    /// Keep `pairing` for `id` (replacing one) and write the file.
    pub fn insert(&mut self, id: &str, pairing: Pairing) -> io::Result<()> {
        self.put(id, pairing);
        self.save()
    }

    /// Forget the pairing with `id` (it no longer verifies) and write the file.
    pub fn remove(&mut self, id: &str) -> io::Result<()> {
        if self.devices.remove(id).is_some() || self.unread.remove(id).is_some() {
            self.save()?;
        }
        Ok(())
    }

    /// Write the file the way the session is written: a private temporary, flushed, renamed
    /// over it, the folder flushed, so a power cut never leaves half a file.
    pub fn save(&self) -> io::Result<()> {
        let mut devices: BTreeMap<String, serde_json::Value> = self.unread.clone();
        for (id, pairing) in &self.devices {
            let entry = serde_json::to_value(Entry::of(pairing)).map_err(io::Error::other)?;
            devices.insert(id.clone(), entry);
        }
        let bytes = serde_json::to_vec(&File { devices }).map_err(io::Error::other)?;
        reborn_core::atomic_write(&self.path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn pairing(tag: u8) -> Pairing {
        Pairing {
            identifier: "11111111-2222-4333-8444-555555555555".into(),
            seed: [tag; 32],
            accessory_public: [tag + 1; 32],
            accessory_id: b"AA:BB".to_vec(),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("reborn-pairings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_pairing_survives_a_restart_in_a_private_file() {
        let root = scratch("kept");
        let mut store = Store::load(&root);
        assert!(store.get("aabbccddeeff").is_none());
        store.insert("aabbccddeeff", pairing(1)).unwrap();
        let again = Store::load(&root);
        assert_eq!(again.get("aabbccddeeff"), Some(&pairing(1)));
        let mode = fs::metadata(root.join(FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pairings_are_per_receiver_and_can_be_forgotten() {
        let root = scratch("each");
        let mut store = Store::load(&root);
        store.insert("a", pairing(1)).unwrap();
        store.insert("b", pairing(2)).unwrap();
        store.remove("a").unwrap();
        let again = Store::load(&root);
        assert!(again.get("a").is_none());
        assert_eq!(again.get("b"), Some(&pairing(2)));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_or_damaged_file_is_no_pairings() {
        let root = scratch("damaged");
        fs::create_dir_all(root.join("state")).unwrap();
        fs::write(root.join(FILE), b"{ not json").unwrap();
        assert!(Store::load(&root).get("a").is_none());
        fs::write(
            root.join(FILE),
            [
                br#"{"devices":{"a":{"identifier":"x","seed":"zz","#.as_slice(),
                br#""accessory_public":"00","accessory_id":""}}}"#.as_slice(),
            ]
            .concat(),
        )
        .unwrap();
        assert!(Store::load(&root).get("a").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn an_entry_that_cannot_be_read_is_written_back_as_it_was() {
        let root = scratch("verbatim");
        fs::create_dir_all(root.join("state")).unwrap();
        let odd = r#"{"identifier":"x","seed":"zz","future":[1,2]}"#;
        fs::write(
            root.join(FILE),
            format!(r#"{{"devices":{{"old":{odd},"also":7}}}}"#),
        )
        .unwrap();
        let mut store = Store::load(&root);
        assert!(store.get("old").is_none());
        assert!(!format!("{store:?}").contains("zz"));
        store.insert("new", pairing(3)).unwrap();
        let text = fs::read_to_string(root.join(FILE)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["devices"]["old"]["future"], serde_json::json!([1, 2]));
        assert_eq!(value["devices"]["also"], serde_json::json!(7));
        assert!(Store::load(&root).get("new").is_some());
        store.remove("old").unwrap();
        let text = fs::read_to_string(root.join(FILE)).unwrap();
        assert!(!text.contains("future") && text.contains("also"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hex_round_trips_and_refuses_odd_input() {
        assert_eq!(unhex(&hex(&[0, 1, 254, 255])), Some(vec![0, 1, 254, 255]));
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }
}
