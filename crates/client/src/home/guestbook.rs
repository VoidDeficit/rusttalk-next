//! Guestbooks (#786): short notes from others on the back of profile cards, one
//! guestbook per server. Notes are loaded when a card wants them and again whenever
//! the owner's guestbook changes (its `rev` moves).

use std::collections::HashMap;

use rusttalk_core::guestbook::Mode;
use url::Url;

use super::Home;
use crate::{
    net::{
        Command,
        guestbook::{Change, Note},
    },
    server::{Id, Status},
};

/// What I loaded of each guestbook, by server and owner.
#[derive(Default)]
pub struct Cache {
    books: HashMap<(Url, Id), Book>,
}

#[derive(Default)]
struct Book {
    notes: Option<Vec<Note>>,
    /// The revision last asked for, so a load goes out once per change.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    asked: Option<i64>,
    /// The last load failed. It isn't asked for again by itself until the server
    /// reconnects or I retry, so a failure doesn't turn into a load every frame.
    failed: bool,
}

impl Book {
    fn retry(&mut self) {
        if self.failed {
            self.failed = false;
            self.asked = None;
        }
    }
}

impl Cache {
    /// Forget a server's guestbooks, when I left it or it was removed here.
    pub fn forget(&mut self, server: &Url) {
        self.books.retain(|(address, _), _| address != server);
    }

    /// The server is back: load what failed while it was away.
    pub fn reconnected(&mut self, server: &Url) {
        (self.books.iter_mut())
            .filter(|((address, _), _)| address == server)
            .for_each(|(_, book)| book.retry());
    }
}

impl Home {
    /// The notes I can see in `owner`'s guestbook on server `index`, newest first, or
    /// `None` until they are loaded or when the server has no guestbooks. Loads them
    /// when they are new or changed.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    pub fn guestbook(&mut self, index: usize, owner: Id) -> Option<&[Note]> {
        let server = self.servers.get(index)?;
        let state = server.member(&owner)?.guestbook?;
        let book = (self.guestbooks.books)
            .entry((server.address.clone(), owner))
            .or_default();
        if book.asked != Some(state.rev) && server.status == Status::Online {
            book.asked = Some(state.rev);
            server.send(Command::LoadGuestbook(owner));
        }
        book.notes.as_deref()
    }

    /// Whether the last load of `owner`'s guestbook on server `index` failed.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    pub fn guestbook_failed(&self, index: usize, owner: Id) -> bool {
        let Some(server) = self.servers.get(index) else {
            return false;
        };
        (self.guestbooks.books.get(&(server.address.clone(), owner)))
            .is_some_and(|book| book.failed)
    }

    /// Load `owner`'s guestbook again after a failure: Retry, or the window opening.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    pub fn retry_guestbook(&mut self, index: usize, owner: Id) {
        if let Some(server) = self.servers.get(index)
            && let Some(book) = self
                .guestbooks
                .books
                .get_mut(&(server.address.clone(), owner))
        {
            book.retry();
        }
    }

    /// Loaded notes arrived; a failed load keeps what was shown and says so.
    pub(super) fn guestbook_loaded(&mut self, server: Url, owner: Id, notes: Option<Vec<Note>>) {
        let book = self.guestbooks.books.entry((server, owner)).or_default();
        book.failed = notes.is_none();
        if let Some(notes) = notes {
            book.notes = Some(notes);
        }
    }

    /// Change `owner`'s guestbook on server `index`.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    pub fn change_guestbook(&mut self, index: usize, owner: Id, change: Change) {
        if let Some(server) = self.servers.get(index) {
            server.send(Command::Guestbook(owner, change));
        }
    }

    /// Who may write in my guestbook, on every server and my other devices.
    #[allow(dead_code, reason = "the guestbook window (#789) uses it")]
    pub fn set_guestbook_mode(&mut self, mode: Mode) {
        self.change_profile(|settings, servers| {
            settings.set_guestbook_mode(mode, servers.iter());
            (servers.into_iter())
                .map(|server| (server, Command::SetGuestbookMode(mode)))
                .collect()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_load_waits_for_a_retry_or_a_reconnect() {
        let (a, b) = (
            Url::parse("https://a.test").unwrap(),
            Url::parse("https://b.test").unwrap(),
        );
        let failed = || Book {
            notes: None,
            asked: Some(3),
            failed: true,
        };
        let mut cache = Cache::default();
        cache.books.insert((a.clone(), [1; 32]), failed());
        cache.books.insert((b.clone(), [1; 32]), failed());
        let loaded = Book {
            asked: Some(3),
            ..Book::default()
        };
        cache.books.insert((a.clone(), [2; 32]), loaded);
        cache.reconnected(&a);
        let book = |server: &Url, owner: u8| &cache.books[&(server.clone(), [owner; 32])];
        assert!(!book(&a, 1).failed && book(&a, 1).asked.is_none());
        // Only that server's failures, and nothing that loaded.
        assert!(book(&b, 1).failed && book(&b, 1).asked == Some(3));
        assert_eq!(book(&a, 2).asked, Some(3));
    }

    #[test]
    fn leaving_a_server_forgets_its_guestbooks() {
        let (a, b) = (
            Url::parse("https://a.test").unwrap(),
            Url::parse("https://b.test").unwrap(),
        );
        let mut cache = Cache::default();
        cache.books.insert((a.clone(), [1; 32]), Book::default());
        cache.books.insert((b.clone(), [1; 32]), Book::default());
        cache.forget(&a);
        assert_eq!(cache.books.len(), 1);
        assert!(cache.books.contains_key(&(b, [1; 32])));
    }
}
