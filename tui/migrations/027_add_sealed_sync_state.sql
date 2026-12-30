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

-- sent_as: the number a version goes by at a server of today, which knows one only by its
-- note and number, if its key here isn't made from its number or another has that number.
ALTER TABLE note_versions ADD COLUMN extra TEXT;
ALTER TABLE note_versions ADD COLUMN sent_as INTEGER;

-- Two devices can each make a version with the same number
DROP INDEX IF EXISTS idx_note_versions_composite;
CREATE INDEX idx_note_versions_note_version ON note_versions(note_id, version);

-- The same names as on notes. sync_hash is the last token a server accepted.
ALTER TABLE saved_searches ADD COLUMN content_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN parent_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN hash_chain TEXT;
ALTER TABLE saved_searches ADD COLUMN sync_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN extra TEXT;

-- A deletion is a revision of its own
ALTER TABLE note_deletions ADD COLUMN kind TEXT NOT NULL DEFAULT 'note';
ALTER TABLE note_deletions ADD COLUMN token TEXT;
ALTER TABLE note_deletions ADD COLUMN hash_chain TEXT;

-- There is a row while this device has joined a sealed account. sync_key is ciphertext
-- under the vault's master key. A table of its own, because sync_metadata is rewritten
-- whole, and so that nothing copies the key along with it.
CREATE TABLE sealed_sync (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    sync_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    key_id TEXT NOT NULL,
    cursor TEXT,
    last_full_pull TEXT
);

-- What the server sent that didn't open, or wasn't what it claimed to be
CREATE TABLE unverified_items (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    rev TEXT NOT NULL,
    reason TEXT NOT NULL,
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

INSERT INTO schema_version (version, applied_at) VALUES (27, datetime('now'));
