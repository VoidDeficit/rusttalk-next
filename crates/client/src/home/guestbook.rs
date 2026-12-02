//! Guestbooks (#786): short notes from others, opened from a profile card, one
//! guestbook per server. Notes are loaded when the window wants them and again
//! whenever the owner's guestbook changes (its `rev` moves).

use std::collections::HashMap;

use eframe::egui::{self, Label, Ui};
use rusttalk_core::guestbook::{Mode, NOTE_CHARS};
use url::Url;

use super::{Home, member_face};
use crate::{
    emoji,
    net::{
        Command,
        guestbook::{Change, Note},
    },
    profile::{clean_note, note_problem},
    server::{Id, Server, Status},
    ui,
};

/// The open guestbook window: whose, on which server, and my draft.
pub struct View {
    index: usize,
    owner: Id,
    draft: String,
    /// Changing my note that is already there.
    editing: bool,
}

pub fn open(home: &mut Home, index: usize, owner: Id) {
    home.guestbook_view = Some(View {
        index,
        owner,
        draft: String::new(),
        editing: false,
    });
}

/// Whether a card shows its Guestbook button: on my own always, on others' while open.
pub fn shown_on_card(state: Option<rusttalk_core::guestbook::State>, me: bool) -> bool {
    state.is_some_and(|state| me || matches!(state.mode, Mode::Approve | Mode::Open))
}

fn when(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .map(|at| crate::i18n::time(at.with_timezone(&chrono::Local), "time.day_clock"))
        .unwrap_or_default()
}

/// One note: who wrote it and when, the text, and buttons for what I may do with it.
fn note_row(
    ui: &mut Ui,
    server: &Server,
    note: &Note,
    actions: &[(&str, Change)],
    changes: &mut Vec<Change>,
) {
    let name = server.member_name(&note.writer);
    ui.horizontal(|ui| {
        member_face(
            ui,
            server.member(&note.writer),
            &note.writer,
            &name,
            32.0,
            false,
        );
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = ui::SPACE_S;
                ui.add(Label::new(ui::bold(&name)).truncate());
                ui.label(ui::caption(when(note.written_at)));
            });
            let text = emoji::replace(&note.text, &server.dir.emoji).into_owned();
            ui.add(Label::new(emoji::text(text)).wrap());
            if !actions.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (label, change) in actions {
                        if ui::secondary(ui, label).clicked() {
                            changes.push(change.clone());
                        }
                    }
                });
            }
        });
    });
    ui.add_space(ui::SPACE_S);
}

/// Writing in someone else's guestbook: my note as it stands, or the field to write it.
fn write_part(
    ui: &mut Ui,
    view: &mut View,
    (server, mode, name): (&Server, Mode, &str),
    mine: Option<&Note>,
    changes: &mut Vec<Change>,
) {
    let me = server.dir.me;
    if let (Some(note), false) = (mine, view.editing) {
        let mut actions = vec![(t!("common.edit"), Change::Write(String::new()))];
        actions.push((t!("guestbook.withdraw"), Change::Remove(me)));
        let mut picked = Vec::new();
        note_row(ui, server, note, &actions, &mut picked);
        if !note.approved {
            ui.label(ui::caption(t!("guestbook.waiting_yours", name = name)));
        }
        for change in picked {
            match change {
                Change::Write(_) => {
                    view.editing = true;
                    view.draft.clone_from(&note.text);
                }
                other => changes.push(other),
            }
        }
        return;
    }
    if !matches!(mode, Mode::Approve | Mode::Open) {
        ui.label(ui::caption(t!("guestbook.closed")));
        return;
    }
    let heading = ui.label(ui::bold(t!("guestbook.write")));
    let field = ui::field(&mut view.draft)
        .char_limit(NOTE_CHARS)
        .hint_text(t!("guestbook.hint"))
        .desired_width(f32::INFINITY);
    ui.add(field).labelled_by(heading.id);
    let note = clean_note(&view.draft);
    let problem = note_problem(&note);
    ui::error_text(ui, problem.as_deref());
    if mode == Mode::Approve {
        ui.label(ui::caption(t!("guestbook.approval_hint", name = name)));
    }
    ui.horizontal(|ui| {
        let ok = !note.is_empty() && problem.is_none();
        let save = ui.add_enabled_ui(ok, |ui| ui::primary(ui, t!("guestbook.save")));
        if save.inner.clicked() {
            changes.push(Change::Write(note.clone()));
            view.editing = false;
            view.draft.clear();
        }
        if view.editing && ui::secondary(ui, t!("common.cancel")).clicked() {
            view.editing = false;
            view.draft.clear();
        }
    });
    ui.add_space(ui::SPACE_M);
}

/// The guestbook window, while one is open.
pub fn dialog(ctx: &egui::Context, home: &mut Home) {
    let Some(mut view) = home.guestbook_view.take() else {
        return;
    };
    let state =
        (home.servers.get(view.index)).and_then(|server| server.member(&view.owner)?.guestbook);
    let Some(state) = state else {
        return;
    };
    let notes = home.guestbook(view.index, view.owner).map(<[Note]>::to_vec);
    let server = &home.servers[view.index];
    let me = server.dir.me;
    let own = view.owner == me;
    let name = server.member_name(&view.owner);
    let title = if own {
        t!("guestbook.mine").to_string()
    } else {
        t!("guestbook.title", name = name).to_string()
    };
    let mut changes = Vec::new();
    let mut close = false;
    let ((), dismissed) = ui::dialog(ctx, "guestbook", &title, |ui| {
        let Some(notes) = &notes else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(ui::caption(t!("guestbook.loading")));
            });
            return;
        };
        if own {
            if !matches!(state.mode, Mode::Approve | Mode::Open) {
                ui.label(ui::caption(t!("guestbook.mine_off")));
                ui.add_space(ui::SPACE_S);
            }
            let waiting: Vec<_> = notes.iter().filter(|note| !note.approved).collect();
            if !waiting.is_empty() {
                ui::caption_label(ui, t!("guestbook.waiting"));
                for note in waiting {
                    let actions = [
                        (
                            t!("guestbook.approve"),
                            Change::Approve(note.writer, note.signature.clone()),
                        ),
                        (t!("common.delete"), Change::Remove(note.writer)),
                    ];
                    note_row(ui, server, note, &actions, &mut changes);
                }
                ui.add_space(ui::SPACE_S);
            }
        } else {
            let mine = notes.iter().find(|note| note.writer == me);
            let about = (server, state.mode, name.as_str());
            write_part(ui, &mut view, about, mine, &mut changes);
        }
        let shown: Vec<_> = (notes.iter())
            .filter(|note| note.approved && (own || note.writer != me))
            .collect();
        ui::caption_label(ui, t!("guestbook.shown"));
        if shown.is_empty() {
            ui.label(ui::caption(t!("guestbook.empty")));
        }
        for note in shown {
            let delete = [(t!("common.delete"), Change::Remove(note.writer))];
            let actions: &[_] = if own { &delete } else { &[] };
            note_row(ui, server, note, actions, &mut changes);
        }
        ui::footer(ui, |ui| {
            close = ui::secondary(ui, t!("common.close")).clicked();
        });
    });
    for change in changes {
        home.change_guestbook(view.index, view.owner, change);
    }
    if !close && !dismissed {
        home.guestbook_view = Some(view);
    }
}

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

    /// Notes sealed under a space key I lacked can be read now: load those again.
    pub fn keys_arrived(&mut self, server: &Url, owners: &[Id]) {
        for owner in owners {
            if let Some(book) = self.books.get_mut(&(server.clone(), *owner)) {
                book.asked = None;
            }
        }
    }

    /// Drop notes signed by a device that is `revoked(writer, device)` now.
    pub fn drop_notes(&mut self, server: &Url, revoked: impl Fn(&Id, &Id) -> bool) {
        (self.books.iter_mut())
            .filter(|((address, _), _)| address == server)
            .filter_map(|(_, book)| book.notes.as_mut())
            .for_each(|notes| notes.retain(|note| !revoked(&note.writer, &note.device)));
    }

    #[cfg(test)]
    pub fn holds(&self, server: &Url) -> bool {
        self.books.keys().any(|(address, _)| address == server)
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

    /// Loaded notes arrived; a failed load keeps what was shown and says so. A load for a
    /// server I left meanwhile is dropped.
    pub(super) fn guestbook_loaded(&mut self, server: Url, owner: Id, notes: Option<Vec<Note>>) {
        if self.index(&server).is_none() {
            return;
        }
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
    fn revoked_devices_lose_their_notes_and_keys_bring_a_reload() {
        let (a, b) = (
            Url::parse("https://a.test").unwrap(),
            Url::parse("https://b.test").unwrap(),
        );
        let note = |writer: u8, device: u8| Note {
            writer: [writer; 32],
            device: [device; 32],
            text: "hi".into(),
            written_at: 0,
            approved: true,
            signature: String::new(),
        };
        let book = || Book {
            notes: Some(vec![note(2, 20), note(3, 30)]),
            asked: Some(4),
            failed: false,
        };
        let mut cache = Cache::default();
        cache.books.insert((a.clone(), [1; 32]), book());
        cache.books.insert((b.clone(), [1; 32]), book());
        cache.drop_notes(&a, |writer, device| {
            *writer == [2; 32] && *device == [20; 32]
        });
        let writers = |cache: &Cache, server: &Url| -> Vec<u8> {
            let notes = cache.books[&(server.clone(), [1; 32])].notes.as_ref();
            notes.unwrap().iter().map(|note| note.writer[0]).collect()
        };
        assert_eq!(writers(&cache, &a), [3]);
        assert_eq!(writers(&cache, &b), [2, 3], "only that server's view");

        cache.keys_arrived(&a, &[[1; 32], [7; 32]]);
        assert_eq!(cache.books[&(a.clone(), [1; 32])].asked, None);
        assert_eq!(cache.books[&(b, [1; 32])].asked, Some(4));
        assert!(
            !cache.books.contains_key(&(a, [7; 32])),
            "nothing new is made up"
        );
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
