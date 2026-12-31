-- Room for what sealed sync has to remember. Nothing uses it until a device holds a sync
-- key: until then everything here keeps the value it gets now.

-- only_binned: putting the note in the bin is its only unsent change. Today that is worked
-- out by comparing hashes, which random tokens make impossible.
--
-- deleted_elsewhere: the note is only still here because another device deleted it for
-- good. remote_deleted_at isn't that: it starts the bin's 30 days for any note that
-- arrived there from outside this device, one that is merely in the bin elsewhere too.
--
-- accepted_token: the hash or token of the last revision a server accepted, or that was
-- taken from one. sync_hash isn't that: only putting a note in the bin writes it, and it
-- stays when the note moves on.
--
-- extra: fields of the item's body that this version doesn't know, as ciphertext, like
-- content.
ALTER TABLE notes ADD COLUMN only_binned INTEGER NOT NULL DEFAULT 0;
ALTER TABLE notes ADD COLUMN deleted_elsewhere INTEGER NOT NULL DEFAULT 0;
ALTER TABLE notes ADD COLUMN accepted_token TEXT;
ALTER TABLE notes ADD COLUMN extra TEXT;

-- The two can't be told apart for what is there already, so this goes by the rule that
-- leaves a note out of a first sync
UPDATE notes SET deleted_elsewhere = 1
WHERE deleted = 1 AND needs_sync = 0 AND remote_deleted_at IS NOT NULL;

-- A note with nothing unsent is what the server has. Of any other it isn't certain what the
-- server had last. A device that hasn't synced may have its notes from a backup, which
-- marks none as unsent.
UPDATE notes SET accepted_token = content_hash
WHERE needs_sync = 0 AND synced_at IS NOT NULL
  AND EXISTS (SELECT 1 FROM sync_metadata WHERE last_sync_at IS NOT NULL)
  AND id NOT IN (SELECT note_id FROM note_sync_metadata WHERE last_sync_status = 'conflict');

ALTER TABLE note_versions ADD COLUMN extra TEXT;

-- Two devices can each make a version with the same number
DROP INDEX IF EXISTS idx_note_versions_composite;
CREATE INDEX idx_note_versions_note_version ON note_versions(note_id, version);

-- The same names as on notes. sync_hash is the last token a server accepted.
ALTER TABLE saved_searches ADD COLUMN content_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN parent_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN hash_chain TEXT;
ALTER TABLE saved_searches ADD COLUMN sync_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN extra TEXT;

-- A deletion is a revision of its own. accepted_token is what the item had, as on notes:
-- once the deletion is sent, that is its own token.
ALTER TABLE note_deletions ADD COLUMN kind TEXT NOT NULL DEFAULT 'note';
ALTER TABLE note_deletions ADD COLUMN token TEXT;
ALTER TABLE note_deletions ADD COLUMN hash_chain TEXT;
ALTER TABLE note_deletions ADD COLUMN accepted_token TEXT;

-- To find what is still to be sent without reading every version and every file for it
CREATE INDEX idx_note_versions_unsent ON note_versions(pushed, note_id, version_key);
CREATE INDEX idx_attachments_unsent ON attachments(pushed, id);
CREATE INDEX idx_notes_never_accepted ON notes(id) WHERE needs_sync = 0 AND accepted_token IS NULL;
-- The guard against mass deletions counts by it while the user's saves wait
CREATE INDEX idx_notes_remote_deleted ON notes(remote_deleted_at, deleted) WHERE remote_deleted_at IS NOT NULL;

-- The deletion that a held note was deleted by, so that what the user decides builds on it.
-- Today's sync has none of this.
ALTER TABLE held_deletions ADD COLUMN token TEXT;
ALTER TABLE held_deletions ADD COLUMN hash_chain TEXT;

-- There is a row while this device has joined a sealed account. sync_key is ciphertext
-- under the vault's master key. A table of its own, because sync_metadata is rewritten
-- whole, and so that nothing copies the key along with it. pulling_all: a pull from the
-- beginning is under way, and goes on from the cursor.
CREATE TABLE sealed_sync (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    sync_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    key_id TEXT NOT NULL,
    cursor TEXT,
    last_full_pull TEXT,
    pulling_all INTEGER NOT NULL DEFAULT 0,
    -- How many pulls from the beginning were begun, so that one at its first page notices another
    full_pulls INTEGER NOT NULL DEFAULT 0
);

-- What the server sent that didn't open, or wasn't what it claimed to be. rev is its name for
-- the revision, if that could be read. replaced: the user has this device's copy put over it.
-- note_id: which note a version is of, if that is known.
CREATE TABLE unverified_items (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    rev TEXT,
    reason TEXT NOT NULL,
    replaced INTEGER NOT NULL DEFAULT 0,
    note_id TEXT,
    PRIMARY KEY (kind, id)
);

-- What the server refused by itself. token is the revision it refused, and there is none
-- for a file, which never changes.
CREATE TABLE held_back_items (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    token TEXT,
    reason TEXT NOT NULL,
    refused_at TEXT NOT NULL,
    PRIMARY KEY (kind, id)
);

-- How often in a row the upload of a file was lost, though the connection was there
CREATE TABLE lost_uploads (
    id TEXT PRIMARY KEY NOT NULL,
    lost INTEGER NOT NULL
);

-- Versions that came before their note, as they came: sealed
CREATE TABLE waiting_versions (
    id TEXT PRIMARY KEY NOT NULL,
    note_id TEXT NOT NULL,
    rev TEXT NOT NULL,
    data BLOB NOT NULL
);
CREATE INDEX idx_waiting_versions_note ON waiting_versions(note_id);

-- Files of notes that a sync removed. They go once it's known that nothing else names them,
-- which takes reading every note, so it's done for all of them at the end of a sync.
CREATE TABLE freed_files (
    id TEXT PRIMARY KEY NOT NULL
);

INSERT INTO schema_version (version, applied_at) VALUES (27, datetime('now'));
