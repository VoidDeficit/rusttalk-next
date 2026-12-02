//! Guestbooks (#786): short notes from others on the back of a member's profile card,
//! one per writer, kept on the server they were written on. Notes are sealed as
//! [`Metadata::GuestbookNote`](crate::keys::Metadata::GuestbookNote) under [`note_id`],
//! so the server can't move one to another guestbook or pass it off as someone else's.

use serde::{Deserialize, Serialize};

/// The most characters in one note.
pub const NOTE_CHARS: usize = 140;
/// The most notes a guestbook shows.
pub const MAX_SHOWN: u32 = 20;
/// The most notes waiting for the owner's approval at once.
pub const MAX_WAITING: u32 = 20;
/// Waiting notes the owner never approved go after this many seconds (30 days).
pub const WAITING_SECONDS: i64 = 30 * 86_400;

/// Who may write in a member's guestbook.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Nobody writes, and nobody but the owner sees the notes.
    Off,
    /// New notes wait until the owner approves them.
    #[default]
    Approve,
    /// New notes show right away.
    Open,
    /// From a newer server; apps treat it as off.
    #[serde(other)]
    Unknown,
}

/// A guestbook at a glance, in the member list and `member_changed` notices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub mode: Mode,
    /// Notes others see (0 while the guestbook is off).
    pub shown: u32,
    /// Goes up on every change, waiting notes included, so apps know when to refetch.
    pub rev: i64,
}

/// One note as `GET /v1/members/{owner}/guestbook` lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// The writer's person ID, base64url.
    pub writer: String,
    pub note_ct: String,
    /// When it was written or last changed, in unix seconds.
    pub written_at: i64,
    /// Waiting notes are listed only to the owner and their writer.
    pub approved: bool,
}

/// The metadata ID a note is sealed under: the owner's and then the writer's person ID.
pub fn note_id(owner: &[u8; 32], writer: &[u8; 32]) -> [u8; 64] {
    let mut id = [0; 64];
    id[..32].copy_from_slice(owner);
    id[32..].copy_from_slice(writer);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_modes_read_as_unknown_and_states_default_to_approval() {
        let mode: Mode = serde_json::from_str("\"friends_only\"").unwrap();
        assert_eq!(mode, Mode::Unknown);
        let state: State = serde_json::from_str(r#"{"mode":"open","shown":2,"rev":7}"#).unwrap();
        assert_eq!(state.mode, Mode::Open);
        assert_eq!(State::default().mode, Mode::Approve);
        assert_ne!(note_id(&[1; 32], &[2; 32]), note_id(&[2; 32], &[1; 32]));
    }
}
