//! Guestbooks (#786) on the wire: loading the notes I may see, writing my own,
//! removing and approving.

use rusttalk_core::{auth::decode, client::KeyClient, guestbook::Refused};
use url::Url;

use super::{Ctx, Update};
use crate::server::Id;

/// A note as shown: who wrote it, the readable text, when, and whether others see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub writer: Id,
    pub text: String,
    pub written_at: i64,
    pub approved: bool,
    /// The writer device's signature, which names this exact note when approving it.
    pub signature: String,
}

/// A change to a guestbook.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "the guestbook window (#789) uses it")]
pub enum Change {
    /// Write or replace my note.
    Write(String),
    /// Withdraw my note, delete one from my guestbook, or remove one as a moderator.
    Remove(Id),
    /// Show a waiting note in my guestbook: the writer's, with this signature.
    Approve(Id, String),
}

/// The notes of `owner`'s guestbook I can read; unreadable ones are left out.
pub(super) async fn load(ctx: &Ctx, url: &Url, client: &KeyClient<'_>, owner: Id) {
    let notes = match client.guestbook(&owner).await {
        Ok(notes) => Some(
            (notes.iter())
                .filter_map(|note| {
                    let text = client.open_guestbook_note(&owner, note).ok()?;
                    Some(Note {
                        writer: decode::<32>(&note.writer).ok()?,
                        text: crate::profile::received_note(&text)?,
                        written_at: note.written_at,
                        approved: note.approved,
                        signature: note.signature.clone(),
                    })
                })
                .collect(),
        ),
        Err(error) => {
            tracing::warn!(error = %format_args!("{error:#}"), "loading a guestbook failed");
            None
        }
    };
    ctx.send(Update::Guestbook(url.clone(), owner, notes));
}

/// Send `change` to `owner`'s guestbook. The owner's `member_changed` notice brings
/// the result, so nothing is reloaded here.
pub(super) async fn change(ctx: &Ctx, client: &KeyClient<'_>, owner: Id, change: Change) {
    let result = match &change {
        Change::Write(text) => client.write_guestbook_note(&owner, text.as_bytes()).await,
        Change::Remove(writer) => client.remove_guestbook_note(&owner, writer).await,
        Change::Approve(writer, signature) => {
            client.approve_guestbook_note(writer, signature).await
        }
    };
    if let Err(error) = result {
        tracing::warn!(error = %format_args!("{error:#}"), "changing a guestbook failed");
        let code = error.downcast_ref::<Refused>().map(|r| r.code.as_str());
        ctx.send(Update::Failed(refusal(code).into()));
    }
}

fn refusal(code: Option<&str>) -> &'static str {
    match code {
        Some("guestbook_full") => t!("guestbook.full"),
        Some("guestbook_off") => t!("guestbook.closed"),
        Some("timed_out") => t!("guestbook.timed_out"),
        _ => t!("guestbook.failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_say_why() {
        assert_eq!(refusal(Some("guestbook_full")), t!("guestbook.full"));
        assert_eq!(refusal(Some("guestbook_off")), t!("guestbook.closed"));
        assert_eq!(refusal(None), t!("guestbook.failed"));
    }
}
