//! Audiobookshelf playlists and collections, the application's side: a book added to a list,
//! taken out of it, or made the first of a new one is sent to the server by the browse worker
//! (the pages already show it).
use crate::audiobookshelf_browse::Call;
use crate::*;
use reborn_core::{AbsListKind, AbsListRef};
use reborn_platform::audiobookshelf::{Client, Error, PlaylistEntry};

/// One change of a playlist or a collection.
#[derive(Clone, Debug)]
pub(crate) enum ListCall {
    Add {
        list: AbsListRef,
        item: String,
    },
    Remove {
        list: AbsListRef,
        item: String,
    },
    New {
        kind: AbsListKind,
        library: String,
        name: String,
        item: String,
    },
}

impl ListCall {
    /// What the call is about: a newer change of the same book and list makes an older answer
    /// stale.
    pub(crate) fn key(&self) -> String {
        match self {
            ListCall::Add { list, item } | ListCall::Remove { list, item } => {
                format!("{}:{}:{item}", list.kind.key(), list.id)
            }
            ListCall::New {
                kind, name, item, ..
            } => format!("new:{}:{name}:{item}", kind.key()),
        }
    }

    pub(crate) fn carry_out(self, client: &Client) -> Result<(), Error> {
        match self {
            ListCall::Add { list, item } => match list.kind {
                AbsListKind::Playlist => client
                    .add_to_playlist(&list.id, &[PlaylistEntry::book(&item)])
                    .map(|_| ()),
                AbsListKind::Collection => client.add_to_collection(&list.id, &[item]).map(|_| ()),
            },
            ListCall::Remove { list, item } => match list.kind {
                AbsListKind::Playlist => client
                    .remove_from_playlist(&list.id, &[PlaylistEntry::book(&item)])
                    .map(|_| ()),
                AbsListKind::Collection => {
                    client.remove_from_collection(&list.id, &[item]).map(|_| ())
                }
            },
            ListCall::New {
                kind,
                library,
                name,
                item,
            } => match kind {
                AbsListKind::Playlist => client
                    .create_playlist(&library, &name, &[PlaylistEntry::book(&item)])
                    .map(|_| ()),
                AbsListKind::Collection => client
                    .create_collection(&library, &name, &[item])
                    .map(|_| ()),
            },
        }
    }
}

impl Runtime {
    /// The listener changed a list of the server.
    pub(crate) fn abs_list_request(&mut self, call: ListCall) -> Result<(), String> {
        self.abs_send(Call::List(call))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(kind: AbsListKind) -> AbsListRef {
        AbsListRef {
            kind,
            id: "l1".into(),
        }
    }

    #[test]
    fn a_change_is_about_one_book_in_one_list() {
        let add = ListCall::Add {
            list: list(AbsListKind::Playlist),
            item: "b1".into(),
        };
        let remove = ListCall::Remove {
            list: list(AbsListKind::Playlist),
            item: "b1".into(),
        };
        // An add and the remove after it are about the same thing: only the newer answer counts.
        assert_eq!(add.key(), remove.key());
        let other = ListCall::Add {
            list: list(AbsListKind::Collection),
            item: "b1".into(),
        };
        assert_ne!(add.key(), other.key());
        let new = ListCall::New {
            kind: AbsListKind::Playlist,
            library: "lib".into(),
            name: "Road trip".into(),
            item: "b1".into(),
        };
        assert_ne!(new.key(), add.key());
    }
}
