//! Separate download records and pending activity by server and listener.
use crate::*;
use std::hash::{Hash, Hasher};

#[derive(Clone, PartialEq)]
pub(crate) struct Storage {
    pub root: PathBuf,
    suffix: String,
    pub identity: u64,
}
impl Storage {
    pub fn identity(url: &str, user: &str) -> u64 {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (url.trim_end_matches('/'), user).hash(&mut hash);
        hash.finish()
    }

    pub fn new(root: &Path, service: &str, identity: u64) -> Self {
        let tag = format!("{service}-{identity:016x}");
        let marker = root.join(format!("state/{service}-owner"));
        // Only the account present on upgrade can inherit the unscoped files.
        // A signed-out upgrade reserves those files without exposing them.
        if !marker.exists() {
            let _ = std::fs::create_dir_all(root.join("state"));
            let _ = reborn_core::atomic_write(&marker, tag.as_bytes());
        }
        if identity != 0 && std::fs::read_to_string(marker).as_deref().ok() == Some(&tag) {
            return Self {
                root: root.into(),
                suffix: String::new(),
                identity,
            };
        }
        let base = root.join("accounts").join(&tag);
        let _ = std::fs::create_dir_all(base.join("state"));
        Self {
            root: base,
            suffix: tag,
            identity,
        }
    }
    pub fn media(&self, path: &Path) -> PathBuf {
        if self.suffix.is_empty() {
            path.into()
        } else {
            path.join(&self.suffix)
        }
    }
}

#[derive(Default)]
pub(crate) struct Availability {
    retry: Option<Instant>,
    pub reason: Option<&'static str>,
}
impl Availability {
    pub fn failed(&mut self, auth: bool) {
        self.reason = Some(if auth {
            "Sign in again"
        } else {
            "Server unavailable"
        });
        self.retry = Some(Instant::now() + Duration::from_secs(if auth { 300 } else { 30 }));
    }
    pub fn due(&mut self) -> bool {
        if self.retry.is_some_and(|t| Instant::now() >= t) {
            self.retry = Some(Instant::now() + Duration::from_secs(60));
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_original_owner_uses_existing_downloads() {
        let root = std::env::temp_dir().join(format!("reborn-scope-{}", std::process::id()));
        let first = Storage::new(&root, "abs", 1);
        let second = Storage::new(&root, "abs", 2);
        assert_eq!(first.root, root);
        assert_ne!(first.media(&root), second.media(&root));
        assert_eq!(Storage::new(&root, "abs", 1).root, root);
        assert_eq!(Storage::new(&root, "nd", 2).root, root);
        let _ = std::fs::remove_dir_all(root);
    }
}
