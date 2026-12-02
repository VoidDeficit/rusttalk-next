use super::*;
use crate::testing::{app, as_person, person};
use serde_json::json;

/// A server of `people` with a space key epoch, so notes can be checked.
async fn server(dir: &std::path::Path, people: u8) -> anyhow::Result<App> {
    let app = app(dir, people).await?;
    let mut db = app.db.acquire().await?;
    keys::init_space(&mut db, &keys::space(&app).id).await?;
    query("INSERT INTO key_epochs (scope_id, epoch, commitment) VALUES (?, 1, zeroblob(32))")
        .bind(encode(&keys::space(&app).id))
        .execute(&mut *db)
        .await?;
    Ok(app)
}

/// Ciphertext the server accepts for epoch 1: it never sees inside.
fn sealed(byte: u8) -> String {
    let mut bytes = 1i64.to_be_bytes().to_vec();
    bytes.extend([byte; 60]);
    encode(&bytes)
}

async fn put(app: &App, writer: u8, owner: u8, note_ct: String) -> ApiResult<StatusCode> {
    let body = Ok(Json(NewNote { note_ct }));
    write(
        State(app.clone()),
        as_person(writer),
        Path(encode(&person(owner))),
        body,
    )
    .await
}

/// Who wrote the notes `reader` sees in `owner`'s guestbook, and whether each shows.
async fn seen(app: &App, reader: u8, owner: u8) -> anyhow::Result<Vec<(u8, bool)>> {
    let notes = list(
        State(app.clone()),
        as_person(reader),
        Path(encode(&person(owner))),
    )
    .await?;
    Ok(notes
        .0
        .iter()
        .map(|note| (decode::<32>(&note.writer).unwrap()[0], note.approved))
        .collect())
}

async fn set_mode(app: &App, who: u8, mode: &str) -> ApiResult<StatusCode> {
    let body = serde_json::from_value(json!({ "guestbook_mode": mode })).unwrap();
    metadata::update_profile(State(app.clone()), as_person(who), Ok(Json(body))).await
}

async fn glance(app: &App, owner: u8) -> anyhow::Result<rusttalk_core::guestbook::State> {
    let mut db = app.db.acquire().await?;
    let profile = metadata::profile(&mut db, &person(owner)).await?.unwrap();
    Ok(profile.guestbook.unwrap())
}

async fn approve_as(app: &App, owner: u8, writer: u8) -> ApiResult<StatusCode> {
    approve(
        State(app.clone()),
        as_person(owner),
        Path(encode(&person(writer))),
    )
    .await
}

#[tokio::test]
async fn waiting_notes_show_only_to_owner_and_writer_until_approved() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path(), 4).await?;
    let mut events = app.changes.subscribe();
    assert_eq!(put(&app, 2, 3, sealed(1)).await?, StatusCode::NO_CONTENT);
    assert!(events.try_recv().is_ok(), "apps hear of it at once");
    assert_eq!(seen(&app, 4, 3).await?, []);
    assert_eq!(seen(&app, 2, 3).await?, [(2, false)]);
    assert_eq!(seen(&app, 3, 3).await?, [(2, false)]);
    let before = glance(&app, 3).await?;
    assert_eq!((before.mode, before.shown), (Mode::Approve, 0));

    // Only the owner approves: the route takes the guestbook from who is signed in.
    assert_eq!(
        approve_as(&app, 4, 2).await.unwrap_err().code,
        "note_not_found"
    );
    assert_eq!(approve_as(&app, 3, 2).await?, StatusCode::NO_CONTENT);
    assert_eq!(seen(&app, 4, 3).await?, [(2, true)]);
    let after = glance(&app, 3).await?;
    assert_eq!(after.shown, 1);
    assert!(after.rev > before.rev);

    // Changing an approved note sends it back for approval.
    put(&app, 2, 3, sealed(2)).await?;
    assert_eq!(seen(&app, 4, 3).await?, []);

    // Open shows notes at once; off hides them from all but the owner and stops writing.
    set_mode(&app, 3, "open").await?;
    put(&app, 4, 3, sealed(3)).await?;
    assert_eq!(seen(&app, 1, 3).await?, [(4, true)]);
    set_mode(&app, 3, "off").await?;
    assert_eq!(seen(&app, 1, 3).await?, []);
    assert_eq!(glance(&app, 3).await?.shown, 0);
    assert_eq!(seen(&app, 3, 3).await?.len(), 2);
    let off = put(&app, 1, 3, sealed(4)).await.unwrap_err();
    assert_eq!(off.code, "guestbook_off");
    Ok(())
}

#[tokio::test]
async fn bad_writes_are_refused() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path(), 3).await?;
    let code = |result: ApiResult<StatusCode>| result.unwrap_err().code;
    assert_eq!(code(put(&app, 2, 2, sealed(1)).await), "own_guestbook");
    assert_eq!(code(put(&app, 2, 9, sealed(1)).await), "member_not_found");
    let tiny = encode(&1i64.to_be_bytes());
    assert_eq!(code(put(&app, 2, 3, tiny).await), "invalid_metadata");
    let huge = encode(&[1i64.to_be_bytes().to_vec(), vec![0; 4096]].concat());
    assert_eq!(code(put(&app, 2, 3, huge).await), "invalid_metadata");
    let mut stale = 2i64.to_be_bytes().to_vec();
    stale.extend([0; 60]);
    assert_eq!(
        code(put(&app, 2, 3, encode(&stale)).await),
        "metadata_epoch_changed"
    );
    assert_eq!(
        code(set_mode(&app, 3, "unknown").await),
        "invalid_guestbook_mode"
    );
    query("INSERT INTO timeouts (person_id, ends_at) VALUES (?, ?)")
        .bind(person(2))
        .bind(i64::MAX)
        .execute(&app.db)
        .await?;
    assert_eq!(code(put(&app, 2, 3, sealed(1)).await), "timed_out");
    Ok(())
}

#[tokio::test]
async fn guestbooks_hold_twenty_shown_and_twenty_waiting_notes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path(), 43).await?;
    let full = |result: ApiResult<StatusCode>| result.unwrap_err().code == "guestbook_full";
    for writer in 2..=21 {
        put(&app, writer, 1, sealed(writer)).await?;
    }
    assert!(full(put(&app, 22, 1, sealed(0)).await));
    // Someone already waiting may still change their note.
    put(&app, 21, 1, sealed(0)).await?;
    for writer in 2..=21 {
        approve_as(&app, 1, writer).await?;
    }
    set_mode(&app, 1, "open").await?;
    assert!(full(put(&app, 22, 1, sealed(0)).await));
    set_mode(&app, 1, "approve").await?;
    for writer in 22..=41 {
        put(&app, writer, 1, sealed(writer)).await?;
    }
    assert!(full(put(&app, 42, 1, sealed(0)).await));
    assert!(full(approve_as(&app, 1, 22).await));
    Ok(())
}

#[tokio::test]
async fn writers_owners_and_moderators_remove_notes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path(), 5).await?;
    query("INSERT INTO member_roles (person_id, role_id) VALUES (?, 'moderator')")
        .bind(person(5))
        .execute(&app.db)
        .await?;
    set_mode(&app, 1, "open").await?;
    for writer in [2, 3, 4] {
        put(&app, writer, 1, sealed(writer)).await?;
    }
    let remove_as = |who: u8, writer: u8| {
        remove(
            State(app.clone()),
            as_person(who),
            Path((encode(&person(1)), encode(&person(writer)))),
        )
    };
    assert_eq!(remove_as(3, 2).await.unwrap_err().code, "permission_denied");
    remove_as(2, 2).await?;
    remove_as(1, 3).await?;
    remove_as(5, 4).await?;
    assert_eq!(remove_as(5, 4).await.unwrap_err().code, "note_not_found");
    assert_eq!(seen(&app, 1, 1).await?, []);
    let audited: Vec<(String, Vec<u8>)> =
        query_as("SELECT action, target_person_id FROM audit_log WHERE action LIKE 'guestbook%'")
            .fetch_all(&app.db)
            .await?;
    assert_eq!(audited, [("guestbook_note_removed".into(), person(4))]);
    Ok(())
}

#[tokio::test]
async fn waiting_notes_expire_and_notes_leave_with_their_people() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = server(dir.path(), 4).await?;
    put(&app, 2, 1, sealed(2)).await?;
    put(&app, 3, 1, sealed(3)).await?;
    query("UPDATE guestbook_notes SET written_at = written_at - ? WHERE writer_id = ?")
        .bind(WAITING_SECONDS)
        .bind(person(2))
        .execute(&app.db)
        .await?;
    assert_eq!(seen(&app, 1, 1).await?, [(3, false)]);
    put(&app, 4, 1, sealed(4)).await?;
    let stored: i64 = query_scalar("SELECT COUNT(*) FROM guestbook_notes")
        .fetch_one(&app.db)
        .await?;
    assert_eq!(stored, 2, "the expired note is gone, not just hidden");
    crate::members::leave(State(app.clone()), as_person(3)).await?;
    assert_eq!(seen(&app, 1, 1).await?, [(4, false)]);
    Ok(())
}
