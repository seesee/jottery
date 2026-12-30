// Deleting an account's notes from the server, and what housekeeping removes from the
// sealed tables and must leave there.

mod common;

use axum::{http::StatusCode, Router};
use common::*;
use jottery_server::{
    app::build_app,
    config::Config,
    db::{BlobRepository, ItemRepository, UserRepository},
    maintenance,
    services::AdminService,
    AppState,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NOTES: &str = "/api/v1/user/notes";
const NOTHING: [i64; 4] = [0; 4];
/// What `prepare_move` stores: a note that names a file, and the file.
const ONE_NOTE: [i64; 4] = [1, 1, 1, 0];

/// State, generation, key id, wrapped key and when the old copy goes.
type Stored = (String, i64, Option<String>, Option<String>, Option<String>);

struct Fixture {
    db: TestDb,
    app: Router,
    state: Arc<AppState>,
    user: String,
    device: String,
    key: String,
    token: String,
}

async fn setup() -> Fixture {
    setup_with(false).await
}

async fn setup_with(refuse_old_format: bool) -> Fixture {
    let db = migrated_db().await;
    let state = state_with(&db.pool, Config { refuse_old_format, ..test_config() });
    let (user, device, key) = account(&db.pool).await;
    let (_, token) = sign_in(&db.pool, &user).await;
    Fixture { app: build_app(state.clone()), db, state, user, device, key, token }
}

impl Fixture {
    async fn delete_notes(&self, body: Option<Value>) -> (StatusCode, Value) {
        call(&self.app, "DELETE", NOTES, Some(&self.token), body).await
    }

    async fn notes_deleted(&self, body: Option<Value>) {
        let (status, reply) = self.delete_notes(body).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    }

    async fn vault(&self) -> Value {
        call(&self.app, "GET", "/api/v2/vault", Some(&self.key), None).await.1
    }

    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).bind(&self.user).execute(&self.db.pool).await.unwrap();
    }

    /// A trigger, or anything else about the database as a whole.
    async fn ddl(&self, sql: &str) {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).execute(&self.db.pool).await.unwrap();
    }

    async fn put(&self, generation: i64, items: impl IntoIterator<Item = Value>, files: &[&str]) {
        put_sealed(&self.db.pool, &self.user, generation, items, files).await;
    }

    async fn rows(&self, generation: i64) -> [i64; 4] {
        sealed_rows(&self.db.pool, &self.user, generation).await
    }

    async fn old_rows(&self) -> [i64; 8] {
        old_rows(&self.db.pool, &self.user).await
    }

    async fn files(&self, generation: i64) -> Vec<String> {
        sqlx::query_scalar("SELECT id FROM blobs WHERE user_id = ? AND generation = ? ORDER BY id")
            .bind(&self.user)
            .bind(generation)
            .fetch_all(&self.db.pool)
            .await
            .unwrap()
    }

    /// The row behind `vault`, with what clients aren't told.
    async fn stored(&self) -> Option<Stored> {
        sqlx::query_as(
            "SELECT state, generation, key_id, wrapped_key, old_copy_expires_at
             FROM vaults WHERE user_id = ?",
        )
        .bind(&self.user)
        .fetch_optional(&self.db.pool)
        .await
        .unwrap()
    }

    async fn has_move(&self) -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vault_moves WHERE user_id = ?)")
            .bind(&self.user)
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    async fn storage_used(&self) -> i64 {
        sqlx::query_scalar("SELECT storage_used_bytes FROM users WHERE id = ?")
            .bind(&self.user)
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    /// The files at `generation` have been unused for this many days.
    async fn unused_for(&self, generation: i64, days: i64) {
        let since = chrono::Utc::now() - chrono::Duration::days(days);
        sqlx::query("UPDATE unused_blobs SET since = ? WHERE user_id = ? AND generation = ?")
            .bind(since.to_rfc3339())
            .bind(&self.user)
            .bind(generation)
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    async fn move_idle_for(&self, days: i64) {
        let then = chrono::Utc::now() - chrono::Duration::days(days);
        sqlx::query("UPDATE vault_moves SET active_at = ? WHERE user_id = ?")
            .bind(then.to_rfc3339())
            .bind(&self.user)
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    async fn housekeeping(&self) {
        maintenance::run_once(&self.db.pool).await.unwrap();
    }
}

fn emptied(generation: i64) -> Option<Stored> {
    Some(("empty".to_string(), generation, None, None, None))
}

// Deleting the server's notes

#[tokio::test]
async fn deleting_the_notes_of_an_account_that_has_moved_leaves_nothing() {
    for refuse in [false, true] {
        let f = setup_with(refuse).await;
        let old_app = app(&f.db.pool);
        fill_old_format(&old_app, &f.key).await;
        let vault = moved(&old_app, &f.key).await;
        // Another move on top, a file that nothing names, and what an earlier move left
        prepare_move(&f.app, &f.key).await;
        f.put(1, [], &["unnamed"]).await;
        f.put(7, [sealed("note", "left", "r", &[])], &[]).await;
        assert_eq!((f.old_rows().await, f.rows(1).await), (OLD_COPY, [1, 1, 2, 1]));
        assert_eq!((f.rows(2).await, f.rows(7).await), (ONE_NOTE, [1, 0, 0, 0]));
        // Another account with the same ids
        let (stranger, _, theirs) = account(&f.db.pool).await;
        fill_old_format(&old_app, &theirs).await;
        moved(&old_app, &theirs).await;
        prepare_move(&f.app, &theirs).await;
        let mut events = f.state.sync_broadcast.subscribe();

        f.notes_deleted(None).await;

        assert_eq!(f.stored().await, emptied(2), "switch {refuse}");
        assert!(!f.has_move().await);
        for generation in [1, 2, 7] {
            assert_eq!(f.rows(generation).await, NOTHING, "{generation}");
        }
        assert_eq!(f.old_rows().await, [0; 8]);
        assert_eq!(f.storage_used().await, 0);
        let (status, reply) =
            try_push_sealed(&f.app, &f.key, &vault, [sealed("note", "late", "r", &[])]).await;
        assert_eq!((status, &reply["code"]), (StatusCode::CONFLICT, &json!("vault_changed")));

        let event = events.try_recv().expect("no live event");
        assert_eq!(event.user_id, f.user);
        assert_ne!(event.source_client_id, f.device, "no device did this: each is to hear");
        assert!(events.try_recv().is_err(), "more than one");

        assert_eq!(old_rows(&f.db.pool, &stranger).await, OLD_COPY);
        assert_eq!(sealed_rows(&f.db.pool, &stranger, 1).await, ONE_NOTE);
        assert_eq!(sealed_rows(&f.db.pool, &stranger, 2).await, ONE_NOTE);

        // Someone who uploads again starts from nothing
        let key = json!({
            "generation": 2, "keyId": new_key_id(), "wrappedKey": "wrapped", "replace": false,
        });
        let (status, reply) =
            call(&f.app, "PUT", "/api/v2/vault/key", Some(&f.key), Some(key)).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(f.rows(2).await, NOTHING);
    }
}

#[tokio::test]
async fn the_generation_goes_above_all_that_the_asking_device_has_seen() {
    for (at_least, expected) in [
        (None, 2),
        (Some(json!(null)), 2),
        (Some(json!(0)), 2),
        (Some(json!(1)), 2),
        (Some(json!(2)), 3),
        (Some(json!(41)), 42),
        (Some(json!(9_007_199_254_740_990_i64)), 9_007_199_254_740_991),
    ] {
        let f = setup().await;
        ready_vault(&f.app, &f.key).await;
        let body = at_least.clone().map(|seen| json!({ "atLeastGeneration": seen }));

        f.notes_deleted(body).await;

        assert_eq!(f.stored().await, emptied(expected), "{at_least:?}");
        let vault = f.vault().await;
        assert_eq!((&vault["state"], &vault["generation"]), (&json!("empty"), &json!(expected)));

        // From an empty one too
        if expected < 100 {
            f.notes_deleted(None).await;
            assert_eq!(f.stored().await, emptied(expected + 1));
        }
    }
}

#[tokio::test]
async fn a_generation_that_no_client_can_have_seen_deletes_nothing() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let before = f.stored().await;
    // The last would leave a generation that a first key can't name
    for bad in [json!(-1), json!("1"), json!(1.5), json!([]), json!(9_007_199_254_740_991_i64)] {
        let (status, reply) =
            f.delete_notes(Some(json!({ "atLeastGeneration": bad.clone() }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {reply}");
        assert_eq!(f.stored().await, before, "{bad}");
    }
}

#[tokio::test]
async fn deleting_notes_still_takes_the_password() {
    let f = setup().await;
    let vault = ready_vault(&f.app, &f.key).await;
    push_sealed(&f.app, &f.key, &vault, [sealed("note", "n", "r", &[])]).await;
    f.sql("UPDATE sessions SET created_at = '2026-01-01T00:00:00+00:00' WHERE user_id = ?").await;

    for (body, expected) in [
        (json!({ "atLeastGeneration": 4 }), StatusCode::FORBIDDEN),
        (json!({ "atLeastGeneration": 4, "currentPassword": "guess" }), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(f.delete_notes(Some(body)).await.0, expected);
        assert_eq!(f.rows(1).await, [1, 0, 0, 0]);
    }
}

#[tokio::test]
async fn an_unmoved_account_has_no_generation_to_go_above() {
    // The client asks for an empty vault above that one, and would believe it got it
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    prepare_move(&f.app, &f.key).await;
    let before = f.old_rows().await;
    for seen in [0, 5] {
        let (status, reply) = f.delete_notes(Some(json!({ "atLeastGeneration": seen }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert_eq!(f.old_rows().await, before);
        assert!(f.has_move().await);
    }
}

#[tokio::test]
async fn deleting_an_unmoved_accounts_notes_ends_its_move() {
    // It keeps its wrapped key, and so isn't empty: the commit would otherwise find
    // nothing changed, and bring the deleted notes back
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    let commit = prepare_move(&f.app, &f.key).await;
    let before = f.storage_used().await;
    let mut events = f.state.sync_broadcast.subscribe();

    f.notes_deleted(None).await;

    let (status, reply) = commit_move(&f.app, &f.key, &commit).await;
    assert_eq!((status, &reply["code"]), (StatusCode::CONFLICT, &json!("move_lost")));
    assert!(!f.has_move().await);
    assert_eq!(f.rows(1).await, NOTHING);

    // Otherwise as ever: searches, deletions and the key stay, and nobody is told
    assert_eq!(f.old_rows().await, [0, 0, 0, 0, 0, 1, 1, 1]);
    assert_eq!(f.stored().await, None);
    assert_eq!(f.vault().await["state"], "legacy");
    assert_eq!(f.storage_used().await, before);
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn deleting_an_unmoved_accounts_notes_succeeds_though_its_copy_cannot_go_yet() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    prepare_move(&f.app, &f.key).await;
    f.ddl("CREATE TRIGGER stop BEFORE DELETE ON blobs BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .await;

    f.notes_deleted(None).await;

    assert_eq!(f.old_rows().await[0], 0);
    assert!(!f.has_move().await);
    f.ddl("DROP TRIGGER stop").await;
    f.housekeeping().await;
    assert_eq!(f.rows(1).await, NOTHING);
}

#[tokio::test]
async fn an_unmoved_account_without_a_move_has_nothing_more_to_delete() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    // From a move long ended, and so housekeeping's
    f.put(5, [sealed("note", "left", "r", &[])], &[]).await;

    f.notes_deleted(None).await;

    assert_eq!(f.old_rows().await, [0, 0, 0, 0, 0, 1, 1, 1]);
    assert_eq!(f.rows(5).await, [1, 0, 0, 0]);
}

#[tokio::test]
async fn an_account_at_the_last_generation_cannot_be_emptied_past_it() {
    const LAST: i64 = 9_007_199_254_740_991;
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.sql("UPDATE vaults SET generation = 9007199254740991 WHERE user_id = ?").await;
    f.put(LAST, [sealed("note", "n", "r", &[])], &[]).await;
    let before = f.stored().await;

    for body in [None, Some(json!({ "atLeastGeneration": 3 }))] {
        let (status, reply) = f.delete_notes(body).await;

        // Going round again would give a new vault a generation that is in use, and one
        // above could never have a key
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
        assert_eq!(f.stored().await, before);
        assert_eq!(f.rows(LAST).await, [1, 0, 0, 0]);
    }
}

#[tokio::test]
async fn deleting_notes_with_the_switch_on_empties_any_account() {
    for (has_notes, at_least, expected) in
        [(true, None, 1), (true, Some(3), 4), (false, None, 1), (false, Some(3), 4)]
    {
        let f = setup_with(true).await;
        if has_notes {
            fill_old_format(&app(&f.db.pool), &f.key).await;
            prepare_move(&app(&f.db.pool), &f.key).await;
        }

        f.notes_deleted(at_least.map(|seen| json!({ "atLeastGeneration": seen }))).await;

        assert_eq!(f.stored().await, emptied(expected));
        assert_eq!(f.old_rows().await, [0; 8]);
        assert_eq!(f.rows(1).await, NOTHING);
        assert!(!f.has_move().await);
        assert_eq!(f.storage_used().await, 0);
    }
}

#[tokio::test]
async fn a_deletion_cut_short_shows_nothing_and_is_finished_later() {
    // Whichever of the two copies it stops at, the other goes at once
    for (table, left) in [
        ("notes", ([1, 0, 0, 0, 0, 1, 1, 1], NOTHING)),
        ("blobs", ([0; 8], [0, 0, 1, 0])),
    ] {
        for uploads_again in [false, true] {
            let f = setup().await;
            fill_old_format(&f.app, &f.key).await;
            let vault = moved(&f.app, &f.key).await;
            let when = if table == "notes" { "1" } else { "OLD.generation = 1" };
            f.ddl(&format!(
                "CREATE TRIGGER stop BEFORE DELETE ON {table} WHEN {when}
                 BEGIN SELECT RAISE(ABORT, 'stop'); END"
            ))
            .await;

            let (status, _) = f.delete_notes(None).await;

            // It has happened: no route can read what is left
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert_eq!((f.old_rows().await, f.rows(1).await), left, "{table}");
            let stored = f.stored().await.unwrap();
            assert_eq!((stored.0.as_str(), stored.1, stored.2, stored.3), ("empty", 2, None, None));
            // Neither format's routes have any of it
            let item = format!("/api/v2/items/note/n?generation=1&keyId={}", vault.1);
            for (method, uri, body, expected) in [
                ("GET", item.as_str(), None, StatusCode::CONFLICT),
                ("GET", "/api/v1/auth/wrapped-key", None, StatusCode::UPGRADE_REQUIRED),
                ("GET", "/api/v1/sync/attachments/f", None, StatusCode::UPGRADE_REQUIRED),
            ] {
                let (status, reply) = call(&f.app, method, uri, Some(&f.key), body).await;
                assert_eq!(status, expected, "{uri}: {reply}");
            }
            assert_eq!(f.storage_used().await, 0);

            if uploads_again {
                // The old copy isn't this vault's, and isn't kept for it either
                let vault = (2, new_key_id());
                let key = json!({
                    "generation": 2, "keyId": vault.1, "wrappedKey": "w", "replace": false,
                });
                call(&f.app, "PUT", "/api/v2/vault/key", Some(&f.key), Some(key)).await;
                push_sealed(&f.app, &f.key, &vault, [sealed("note", "new", "r", &[])]).await;
            }
            f.ddl("DROP TRIGGER stop").await;
            f.housekeeping().await;

            assert_eq!((f.old_rows().await, f.rows(1).await), ([0; 8], NOTHING), "{table}");
            let stored = f.stored().await.unwrap();
            assert_eq!((stored.1, stored.4), (2, None));
            assert_eq!(f.rows(2).await[0], i64::from(uploads_again));
        }
    }
}

#[tokio::test]
async fn of_a_deletion_and_a_commit_at_once_the_deletion_wins() {
    let f = setup().await;
    for round in 0..20 {
        let (user, _, key) = account(&f.db.pool).await;
        let (_, token) = sign_in(&f.db.pool, &user).await;
        fill_old_format(&f.app, &key).await;
        let body = prepare_move(&f.app, &key).await;

        let deletion = call(&f.app, "DELETE", NOTES, Some(&token), None);
        let commit = commit_move(&f.app, &key, &body);
        let (deletion, commit) = if round % 2 == 0 {
            race(&f.db.pool, deletion, commit).await
        } else {
            let (commit, deletion) = race(&f.db.pool, commit, deletion).await;
            (deletion, commit)
        };

        assert_eq!(deletion.0, StatusCode::NO_CONTENT, "{}", deletion.1);
        if commit.0 != StatusCode::OK {
            assert_eq!(commit.1["code"], "move_lost");
        }
        assert_eq!(sealed_rows(&f.db.pool, &user, 1).await, NOTHING);
        assert_eq!(old_rows(&f.db.pool, &user).await[..5], [0; 5]);
    }
}

#[tokio::test]
async fn removing_an_account_removes_every_trace_of_it() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    moved(&f.app, &f.key).await;
    prepare_move(&f.app, &f.key).await;
    f.put(1, [], &["unnamed"]).await;
    let (stranger, _, theirs) = account(&f.db.pool).await;
    fill_old_format(&f.app, &theirs).await;
    moved(&f.app, &theirs).await;
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT m.name FROM sqlite_schema m JOIN pragma_table_info(m.name) c
         WHERE m.type = 'table' AND c.name = 'user_id'",
    )
    .fetch_all(&f.db.pool)
    .await
    .unwrap();
    for table in ["vaults", "vault_moves", "items", "item_blobs", "blobs", "unused_blobs", "notes"] {
        assert!(tables.iter().any(|name| name == table), "{table} isn't checked");
    }

    let user = UserRepository::get_by_id(&f.db.pool, &f.user).await.unwrap();
    AdminService::delete(&f.db.pool, &user).await.unwrap();

    for table in tables {
        let sql = format!("SELECT COUNT(*) FROM {table} WHERE user_id = ?");
        let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&f.user)
            .fetch_one(&f.db.pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "{table}");
    }
    let old_files: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments_data")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(old_files, 1);
    assert_eq!(old_rows(&f.db.pool, &stranger).await, OLD_COPY);
    assert_eq!(sealed_rows(&f.db.pool, &stranger, 1).await, ONE_NOTE);
}

// Housekeeping: files

/// A version of the note `n` that names a file.
fn version_naming(file: &str) -> Value {
    let mut item = naming(sealed("version", "n:1", "v", &[]), &[file]);
    item["noteId"] = json!("n");
    item
}

#[tokio::test]
async fn files_unused_for_a_week_go() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    f.put(
        1,
        [naming(sealed("note", "n", "r", &[]), &["named"]), version_naming("by a version")],
        &["named", "by a version", "unused"],
    )
    .await;
    f.unused_for(1, 6).await;
    f.housekeeping().await;
    assert_eq!(f.files(1).await, ["by a version", "named", "unused"]);

    f.unused_for(1, 8).await;
    f.housekeeping().await;

    assert_eq!(f.files(1).await, ["by a version", "named"]);
    assert_eq!(f.rows(1).await, [2, 2, 2, 0]);
}

#[tokio::test]
async fn a_file_that_a_live_item_names_stays_whatever_its_mark_says() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    let mut gone = sealed("note", "gone", "r", &[]);
    gone["gone"] = json!(true);
    f.put(
        1,
        [naming(sealed("note", "n", "r", &[]), &["named"]), version_naming("by a version"), gone],
        &["named", "by a version", "by a deletion"],
    )
    .await;
    // Marks and a link that no write leaves
    for sql in [
        "INSERT OR IGNORE INTO unused_blobs (user_id, generation, blob_id, since)
         SELECT user_id, generation, id, '' FROM blobs WHERE user_id = ?",
        "INSERT INTO item_blobs (user_id, generation, kind, item_id, blob_id)
         VALUES (?, 1, 'note', 'gone', 'by a deletion')",
    ] {
        f.sql(sql).await;
    }
    f.unused_for(1, 8).await;

    f.housekeeping().await;

    assert_eq!(f.files(1).await, ["by a version", "named"]);
}

#[tokio::test]
async fn many_unused_files_go_and_a_change_between_two_batches_is_seen() {
    let ids: Vec<String> = (10..55).map(|i| format!("f{i}")).collect();
    let files: Vec<&str> = ids.iter().map(String::as_str).collect();
    for (change, left) in [
        ("SELECT 1", 0),
        // A device sends them again, or a note names them, or the vault is emptied
        ("UPDATE unused_blobs SET since = '9999-01-01T00:00:00+00:00'", 25),
        ("DELETE FROM unused_blobs", 25),
        ("UPDATE vaults SET state = 'empty', key_id = NULL", 25),
    ] {
        let f = setup().await;
        ready_vault(&f.app, &f.key).await;
        f.put(1, [], &files).await;
        f.unused_for(1, 8).await;
        // As part of the first batch
        f.ddl(&format!(
            "CREATE TRIGGER change AFTER DELETE ON blobs
             WHEN (SELECT COUNT(*) FROM blobs) = 25 BEGIN {change}; END"
        ))
        .await;

        let cutoff = (chrono::Utc::now() - chrono::Duration::days(7)).to_rfc3339();
        BlobRepository::delete_unused(&f.db.pool, &f.user, &cutoff).await.unwrap();

        assert_eq!(f.files(1).await.len(), left, "{change}");
    }
}

#[tokio::test]
async fn every_file_of_a_copy_held_by_a_move_stays() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    prepare_move(&f.app, &f.key).await;
    // The files can arrive before the notes that name them
    f.put(2, [], &["not named yet"]).await;
    f.unused_for(2, 30).await;

    f.housekeeping().await;

    assert_eq!(f.files(2).await, ["f", "not named yet"]);
    assert_eq!(f.rows(2).await, [1, 1, 2, 1]);
}

// Housekeeping: copies

#[tokio::test]
async fn a_move_idle_for_a_week_goes_with_its_copy() {
    for has_moved in [false, true] {
        let f = setup().await;
        fill_old_format(&f.app, &f.key).await;
        if has_moved {
            moved(&f.app, &f.key).await;
        }
        let commit = prepare_move(&f.app, &f.key).await;
        let generation = 1 + i64::from(has_moved);
        f.move_idle_for(6).await;
        f.housekeeping().await;
        assert!(f.has_move().await);
        assert_eq!(f.rows(generation).await, ONE_NOTE);

        f.move_idle_for(8).await;
        f.housekeeping().await;

        assert!(!f.has_move().await);
        assert_eq!(f.rows(generation).await, NOTHING);
        // And nothing else
        assert_eq!(f.old_rows().await, OLD_COPY);
        assert_eq!(f.rows(1).await, if has_moved { ONE_NOTE } else { NOTHING });
        let (_, reply) = commit_move(&f.app, &f.key, &commit).await;
        assert_eq!(reply["code"], "move_lost");
    }
}

#[tokio::test]
async fn an_old_copy_goes_once_its_time_has_passed() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    moved(&f.app, &f.key).await;
    f.housekeeping().await;
    assert_eq!(f.old_rows().await, OLD_COPY);

    f.sql(
        "UPDATE vaults SET old_copy_expires_at = '2026-01-01T00:00:00+00:00' WHERE user_id = ?",
    )
    .await;
    f.housekeeping().await;

    assert_eq!(f.old_rows().await, [0; 8]);
    assert_eq!(f.stored().await.unwrap().4, None);
    assert_eq!(f.rows(1).await, ONE_NOTE);
}

#[tokio::test]
async fn generations_that_nothing_uses_go() {
    // Of an account that is ready, that has been emptied, and that hasn't moved
    for state in ["ready", "empty", "legacy"] {
        let f = setup().await;
        for _ in 0..3 {
            if f.stored().await.is_none() {
                ready_vault(&f.app, &f.key).await;
            } else {
                moved(&f.app, &f.key).await;
            }
        }
        // At generation 3, with the next being prepared
        prepare_move(&f.app, &f.key).await;
        match state {
            "empty" => {
                f.sql(
                    "UPDATE vaults SET state = 'empty', key_id = NULL, wrapped_key = NULL
                     WHERE user_id = ?",
                )
                .await
            }
            "legacy" => {
                f.sql("DELETE FROM vaults WHERE user_id = ?").await;
                fill_old_format(&f.app, &f.key).await;
            }
            _ => {}
        }
        for generation in [1, 2, 5, 9] {
            f.put(
                generation,
                [naming(sealed("note", "left", "r", &[]), &["f"])],
                &["f", "unnamed"],
            )
            .await;
        }

        f.housekeeping().await;

        for generation in [1, 2, 5, 9] {
            assert_eq!(f.rows(generation).await, NOTHING, "{state}, {generation}");
        }
        let current = if state == "ready" { ONE_NOTE } else { NOTHING };
        assert_eq!(f.rows(3).await, current, "{state}");
        assert_eq!(f.rows(4).await, ONE_NOTE, "{state}: held by a move");
        let old = if state == "legacy" { OLD_COPY } else { [0; 8] };
        assert_eq!(f.old_rows().await, old, "{state}");
    }
}

#[tokio::test]
async fn a_kept_old_copy_is_not_altered() {
    let f = setup().await;
    let (_, _, theirs) = account(&f.db.pool).await;
    for key in [&f.key, &theirs] {
        fill_old_format(&f.app, key).await;
        let mut binned = note("binned", "x", "2024-01-01T00:00:00Z");
        binned["deleted"] = json!(true);
        binned["deletedAt"] = json!("2024-01-01T00:00:00Z");
        push(&f.app, key, json!({ "notes": [binned] })).await;
    }
    moved(&f.app, &f.key).await;
    // Long in the bin, and a file that no note or version needs, in both accounts
    for sql in [
        "UPDATE notes SET server_modified_at = '2020-01-01T00:00:00+00:00'",
        "DELETE FROM note_attachments",
        "UPDATE note_versions SET attachments = '[]'",
        "UPDATE attachments_meta SET unreferenced_at = '2020-01-01T00:00:00+00:00'",
    ] {
        f.ddl(sql).await;
    }
    let before = f.old_rows().await;

    f.housekeeping().await;

    assert_eq!(f.old_rows().await, before);
    // Which it would have been in an account that hasn't moved
    let binned: Vec<String> = sqlx::query_scalar("SELECT user_id FROM notes WHERE deleted = 1")
        .fetch_all(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(binned, [f.user.as_str()]);
    let files: Vec<String> = sqlx::query_scalar("SELECT user_id FROM attachments_meta")
        .fetch_all(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(files, [f.user.as_str()]);
}

#[tokio::test]
async fn a_file_unlinked_in_a_kept_old_copy_is_not_marked() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    moved(&f.app, &f.key).await;
    f.ddl("DELETE FROM note_attachments").await;

    f.housekeeping().await;

    let mark: Option<String> =
        sqlx::query_scalar("SELECT unreferenced_at FROM attachments_meta WHERE user_id = ?")
            .bind(&f.user)
            .fetch_one(&f.db.pool)
            .await
            .unwrap();
    assert_eq!(mark, None);
}

#[tokio::test]
async fn one_accounts_failure_does_not_stop_the_others() {
    // Accounts are gone over in an order the test doesn't know, so one on each side
    let f = setup().await;
    let mut users = Vec::new();
    for _ in 0..6 {
        let (user, _, key) = account(&f.db.pool).await;
        ready_vault(&f.app, &key).await;
        put_sealed(&f.db.pool, &user, 1, [], &["unused"]).await;
        put_sealed(&f.db.pool, &user, 5, [sealed("note", "left", "r", &[])], &[]).await;
        users.push(user);
    }
    f.ddl("UPDATE unused_blobs SET since = '2026-01-01T00:00:00+00:00'").await;
    for table in ["blobs", "items"] {
        f.ddl(&format!(
            "CREATE TRIGGER stop_{table} BEFORE DELETE ON {table} WHEN OLD.user_id = '{}'
             BEGIN SELECT RAISE(ABORT, 'stop'); END",
            users[2]
        ))
        .await;
    }

    f.housekeeping().await;

    for (i, user) in users.iter().enumerate() {
        let files = sealed_rows(&f.db.pool, user, 1).await[2];
        let left = sealed_rows(&f.db.pool, user, 5).await[0];
        let expected = i64::from(i == 2);
        assert_eq!((files, left), (expected, expected), "{i}");
    }
}

// Housekeeping: storage

/// The counted size of what is at a generation, from its parts.
async fn measured(f: &Fixture, generation: i64) -> i64 {
    let mut conn = f.db.pool.acquire().await.unwrap();
    let mut size: i64 = sqlx::query_scalar(
        "SELECT coalesce(sum(length(data)), 0) FROM blobs WHERE user_id = ? AND generation = ?",
    )
    .bind(&f.user)
    .bind(generation)
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let items: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, id FROM items WHERE user_id = ? AND generation = ?")
            .bind(&f.user)
            .bind(generation)
            .fetch_all(&mut *conn)
            .await
            .unwrap();
    for (kind, id) in items {
        size += ItemRepository::size(&mut conn, &f.user, generation, &kind, &id).await.unwrap();
    }
    size
}

#[tokio::test]
async fn storage_is_measured_from_the_vault_in_use() {
    let f = setup().await;
    fill_old_format(&f.app, &f.key).await;
    f.housekeeping().await;
    // The text and tags of a note and its version, and a file
    assert_eq!(f.storage_used().await, 3 + 2 + 3 + 2 + 4);

    let vault = moved(&f.app, &f.key).await;
    let pushed = f.storage_used().await;
    assert_eq!(pushed, measured(&f, 1).await);
    prepare_move(&f.app, &f.key).await;
    // Everything that has a size: earlier revisions, links, a deletion
    let items = [
        naming(sealed("note", "a", "r3", &["r2", "r1"]), &["f", "missing"]),
        sealed("search", "s", "r1", &[]),
    ];
    push_sealed(&f.app, &f.key, &vault, items).await;
    f.sql("UPDATE users SET storage_used_bytes = 123456 WHERE id = ?").await;

    f.housekeeping().await;

    assert_eq!(f.old_rows().await, OLD_COPY);
    assert_eq!(f.rows(2).await, ONE_NOTE);
    assert_eq!(f.storage_used().await, measured(&f, 1).await);

    f.notes_deleted(None).await;
    f.put(2, [sealed("note", "left", "r", &[])], &[]).await;
    f.ddl("CREATE TRIGGER stop BEFORE DELETE ON items BEGIN SELECT RAISE(ABORT, 'stop'); END")
        .await;
    f.housekeeping().await;
    assert_eq!(f.storage_used().await, 0, "an emptied account has nothing, even if rows are left");
}
