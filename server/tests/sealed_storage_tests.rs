// How the database is used: the plans of queries that must not read a whole account, the
// size of what is deleted at a time, and what a deletion leaves in the file.

mod common;

use axum::{http::StatusCode, Router};
use common::*;
use jottery_server::db::{items, moves, BlobRepository, MoveRepository, VaultRepository};
use serde_json::{json, Value};

struct Fixture {
    db: TestDb,
    app: Router,
    user: String,
    key: String,
}

async fn setup() -> Fixture {
    let db = migrated_db().await;
    let (user, _, key) = account(&db.pool).await;
    Fixture { app: app(&db.pool), db, user, key }
}

impl Fixture {
    /// One statement about this account, by its id.
    async fn sql(&self, sql: &str) {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
            .bind(&self.user)
            .execute(&self.db.pool)
            .await
            .unwrap();
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }

    /// The transaction that would delete a table's last row fails, whole.
    async fn keep_the_last_of(&self, table: &str) {
        let trigger = format!(
            "CREATE TRIGGER keep BEFORE DELETE ON {table}
             WHEN (SELECT COUNT(*) FROM {table}) = 1 BEGIN SELECT RAISE(ABORT, 'kept'); END"
        );
        sqlx::query(sqlx::AssertSqlSafe(trigger)).execute(&self.db.pool).await.unwrap();
    }

    async fn vault_key(&self, fields: Value) -> (StatusCode, Value) {
        call(&self.app, "PUT", "/api/v2/vault/key", Some(&self.key), Some(fields)).await
    }
}

// Query plans

#[tokio::test]
async fn a_notes_versions_are_found_without_reading_the_other_items() {
    // Once for each refused note, with every other write waiting
    let db = migrated_db().await;

    assert_eq!(
        query_plan(&db.pool, items::VERSIONS_OF_NOTE).await,
        [
            "SEARCH items USING INDEX idx_items_note (user_id=? AND generation=? AND note_id=?)",
            "USE TEMP B-TREE FOR ORDER BY",
        ]
    );
}

#[tokio::test]
async fn the_items_that_name_a_file_are_found_from_its_links() {
    let db = migrated_db().await;

    let plan = query_plan(&db.pool, items::TOUCH_ITEMS_NAMING).await;

    let of_tables: Vec<&String> = plan
        .iter()
        .filter(|step| [" l ", " i ", " items "].iter().any(|table| step.contains(table)))
        .collect();
    assert_eq!(
        of_tables,
        [
            "SEARCH l USING COVERING INDEX idx_item_blobs_blob \
             (user_id=? AND generation=? AND blob_id=?)",
            "SEARCH i USING INDEX sqlite_autoindex_items_1 \
             (user_id=? AND generation=? AND kind=? AND id=?)",
            "SEARCH items USING COVERING INDEX sqlite_autoindex_items_1 \
             (user_id=? AND generation=? AND kind=? AND id=?)",
        ],
        "{plan:?}"
    );
}

#[tokio::test]
async fn the_files_of_a_page_are_found_from_its_items() {
    let db = migrated_db().await;

    assert_eq!(
        query_plan(&db.pool, items::LINKS_OF_PAGE).await,
        [
            "SEARCH i USING INDEX idx_items_seq (user_id=? AND generation=? AND seq>? AND seq<?)",
            "SEARCH l USING PRIMARY KEY (user_id=? AND generation=? AND kind=? AND item_id=?)",
            "USE TEMP B-TREE FOR ORDER BY",
        ]
    );
}

#[tokio::test]
async fn the_versions_of_deleted_notes_are_found_from_those_notes() {
    // As part of a move's commit, where the other versions can be most of the vault
    let db = migrated_db().await;

    assert_eq!(
        query_plan(&db.pool, items::DELETED_NOTES_VERSIONS).await[..2],
        [
            "SEARCH n USING INDEX sqlite_autoindex_items_1 (user_id=? AND generation=? AND kind=?)",
            "SEARCH i USING INDEX idx_items_note (user_id=? AND generation=? AND note_id=?)",
        ]
    );
}

#[tokio::test]
async fn what_a_copy_lacks_is_found_from_the_accounts_own_rows() {
    // As part of a move's commit, once for each row of the vault. Only a row of the
    // account may be read, and each is looked for in the copy by its name
    let db = migrated_db().await;
    let looked_for = "SEARCH p USING COVERING INDEX sqlite_autoindex_items_1 \
                      (user_id=? AND generation=? AND kind=? AND id=?)";
    let file_looked_for =
        "SEARCH p USING COVERING INDEX sqlite_autoindex_blobs_1 (user_id=? AND generation=? AND id=?)";
    for (sql, own, found) in [
        (moves::ABSENT_ITEMS, "(user_id=? AND generation=?)", looked_for),
        (moves::ABSENT_BLOBS, "(user_id=? AND generation=?)", file_looked_for),
        (moves::ABSENT_OLD_ITEMS[0], "(user_id=?)", looked_for),
        (moves::ABSENT_OLD_ITEMS[1], "(user_id=?)", looked_for),
        (moves::ABSENT_OLD_ITEMS[2], "(user_id=?)", looked_for),
        (moves::ABSENT_OLD_ITEMS[3], "(user_id=?)", looked_for),
        (moves::ABSENT_OLD_BLOBS, "(user_id=?)", file_looked_for),
    ] {
        let plan = query_plan(&db.pool, sql).await;
        assert!(plan[0].starts_with("SEARCH l ") && plan[0].ends_with(own), "{plan:#?}");
        assert!(plan.iter().any(|step| step == found), "{plan:#?}");
        assert!(!plan.iter().any(|step| step.starts_with("SCAN")), "{plan:#?}");
    }
}

// Batches

/// Sizes in MB of which no two fit in one batch, and one is over it by itself.
const LARGE: &str = "(SELECT 'a' AS id, 60 AS mb UNION ALL SELECT 'b', 30 UNION ALL SELECT 'c', 30)";

#[tokio::test]
async fn no_batch_of_a_copys_deletion_holds_much_data() {
    for (table, insert) in [
        (
            "items",
            "INSERT INTO items (user_id, generation, kind, id, rev, ancestors, data, seq, received_at)
             SELECT ?, 2, 'note', id, 'r', '[]', zeroblob(mb << 20), 1, ''",
        ),
        (
            "blobs",
            "INSERT INTO blobs (user_id, generation, id, data, received_at)
             SELECT ?, 2, id, zeroblob(mb << 20), ''",
        ),
    ] {
        let f = setup().await;
        f.sql(&format!("{insert} FROM {LARGE}")).await;
        f.keep_the_last_of(table).await;

        MoveRepository::delete_copy(&f.db.pool, &f.user, 2).await.unwrap_err();
        assert_eq!(f.count(table).await, 1, "{table}: not a batch for each");

        f.sql("DROP TRIGGER keep").await;
        MoveRepository::delete_copy(&f.db.pool, &f.user, 2).await.unwrap();
        assert_eq!(f.count(table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn no_batch_of_an_old_copys_deletion_holds_much_data() {
    let text = "replace(hex(zeroblob(mb << 19)), '0', 'x')";
    let a_note = "INSERT INTO notes (id, user_id, created_at, modified_at, server_modified_at,
                                     content, tags) VALUES ('n', ?, '', '', '', 'x', '[]')"
        .to_string();
    for (table, inserts) in [
        (
            "notes",
            vec![format!(
                "INSERT INTO notes (id, user_id, created_at, modified_at, server_modified_at,
                                    content, tags)
                 SELECT id, ?, '', '', '', {text}, '[]' FROM {LARGE}"
            )],
        ),
        (
            "note_versions",
            vec![
                a_note,
                format!(
                    "INSERT INTO note_versions (user_id, version_key, note_id, version, created_at,
                         synced_at, server_synced_at, content, tags, attachments, reason)
                     SELECT ?, id, 'n', mb, '', '', '', {text}, '[]', '[]', 'sync' FROM {LARGE}"
                ),
            ],
        ),
        (
            "attachments_meta",
            vec![
                format!(
                    "INSERT INTO attachments_meta (id, attachment_id, user_id, filename, mime_type,
                                                   size, created_at)
                     SELECT id, id, ?, 'x', 'x', 1, '' FROM {LARGE}"
                ),
                format!(
                    "INSERT INTO attachments_data (id, data, created_at)
                     SELECT id, zeroblob(mb << 20), '' FROM {LARGE} WHERE ? IS NOT NULL"
                ),
            ],
        ),
    ] {
        let f = setup().await;
        for insert in inserts {
            f.sql(&insert).await;
        }
        f.sql(
            "INSERT INTO vaults (user_id, state, generation, key_id, wrapped_key,
                                 old_copy_expires_at)
             VALUES (?, 'ready', 1, 'key', 'wrapped', '2026-01-01T00:00:00+00:00')",
        )
        .await;
        f.keep_the_last_of(table).await;

        VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap_err();
        assert_eq!(f.count(table).await, 1, "{table}: not a batch for each");

        f.sql("DROP TRIGGER keep").await;
        VaultRepository::delete_old_copy(&f.db.pool, &f.user).await.unwrap();
        assert_eq!(f.count(table).await, 0, "{table}");
        assert_eq!(f.count("attachments_data").await, 0, "{table}");
    }
}

#[tokio::test]
async fn no_batch_of_unused_files_holds_much_data() {
    let f = setup().await;
    ready_vault(&f.app, &f.key).await;
    for insert in [
        "INSERT INTO blobs (user_id, generation, id, data, received_at)
         SELECT ?, 1, id, zeroblob(mb << 20), ''",
        "INSERT INTO unused_blobs (user_id, generation, blob_id, since) SELECT ?, 1, id, '2026'",
    ] {
        f.sql(&format!("{insert} FROM {LARGE}")).await;
    }
    f.keep_the_last_of("blobs").await;
    let delete = || BlobRepository::delete_unused(&f.db.pool, &f.user, "2026-01-01");

    delete().await.unwrap_err();
    assert_eq!(f.count("blobs").await, 1, "not a batch for each");

    f.sql("DROP TRIGGER keep").await;
    assert_eq!(delete().await.unwrap(), 1);
    assert_eq!(f.count("unused_blobs").await, 0);
}

#[tokio::test]
async fn a_first_key_deletes_leftovers_before_it_takes_the_lock_for_itself() {
    let f = setup().await;
    let insert = "INSERT INTO blobs (user_id, generation, id, data, received_at)
                  SELECT ?, 1, id, zeroblob(mb << 20), ''";
    f.sql(&format!("{insert} FROM {LARGE}")).await;
    f.keep_the_last_of("blobs").await;
    let first_key = json!({
        "generation": 1, "keyId": new_key_id(), "wrappedKey": "wrapped", "replace": false,
    });

    let (status, _) = f.vault_key(first_key.clone()).await;

    // What went stays gone, so that sending it again gets further
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(f.count("vaults").await, 0);
    assert_eq!(f.count("blobs").await, 1);

    f.sql("DROP TRIGGER keep").await;
    let (status, reply) = f.vault_key(first_key).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(f.count("blobs").await, 0);
}

// What is left in the file

#[tokio::test]
async fn every_connection_overwrites_what_it_deletes() {
    let db = empty_db().await;
    let mut held = Vec::new();
    for _ in 0..db.pool.options().get_max_connections() {
        let mut conn = db.pool.acquire().await.unwrap();
        let on: i64 =
            sqlx::query_scalar("PRAGMA secure_delete").fetch_one(&mut *conn).await.unwrap();
        assert_eq!(on, 1);
        held.push(conn);
    }
}

#[tokio::test]
async fn a_wrapped_key_that_is_replaced_or_deleted_leaves_the_file() {
    let f = setup().await;
    let holds = |text: &str| f.db.file().windows(text.len()).any(|bytes| bytes == text.as_bytes());
    // As long as a real one, and one that spills over into pages of its own
    let wrapped = |name: &str, length: usize| format!("{name} ").repeat(length / (name.len() + 1));
    let by_name = ["in the old format", "first", "rewrapped", "after a move", "larger"];
    let gone_but = |kept: &str| {
        for name in by_name {
            assert_eq!(holds(&format!("{name} {name} ")), name == kept, "{name}, with {kept}");
        }
    };

    // An upgrade, then a new key: nothing under the old password may be left
    let old = json!({
        "blob": wrapped(by_name[0], 300), "kdfVersion": 1, "kdfIterations": 600_000,
    });
    let (status, _) =
        call(&f.app, "PUT", "/api/v1/auth/wrapped-key", Some(&f.key), Some(old)).await;
    assert_eq!(status, StatusCode::OK);
    gone_but(by_name[0]);
    let commit = |name: &str, length: usize| {
        let (app, key, text) = (f.app.clone(), f.key.clone(), wrapped(name, length));
        async move {
            let mut body = prepare_move(&app, &key).await;
            body["wrappedKey"] = text.into();
            let (status, reply) = commit_move(&app, &key, &body).await;
            assert_eq!(status, StatusCode::OK, "{reply}");
            (reply["generation"].clone(), body["keyId"].clone())
        }
    };
    let (generation, key_id) = commit(by_name[1], 300).await;
    // Kept for thirty days
    assert!(holds("in the old format in the old format "));

    let rewrap = json!({
        "generation": generation, "keyId": key_id, "wrappedKey": wrapped(by_name[2], 8000),
        "replace": true,
    });
    let (status, reply) = f.vault_key(rewrap).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert!(holds("rewrapped rewrapped ") && !holds("first first "));

    commit(by_name[3], 300).await;
    gone_but(by_name[3]);
    commit(by_name[4], 8000).await;
    gone_but(by_name[4]);

    // The account's notes are deleted, key and all
    let (_, token) = sign_in(&f.db.pool, &f.user).await;
    let (status, reply) = call(&f.app, "DELETE", "/api/v1/user/notes", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    gone_but("");
}
