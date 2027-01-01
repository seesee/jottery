-- unrecorded: how many more items from the server couldn't be verified than unverified_items has
-- room for, since the last pull from the beginning was begun.
ALTER TABLE sealed_sync ADD COLUMN unrecorded INTEGER NOT NULL DEFAULT 0;

-- sent_date: modifiedAt as the server wrote it, of an item without a hash of its own, where the
-- way this device writes that date would make another token than the other devices make.
ALTER TABLE notes ADD COLUMN sent_date TEXT;
ALTER TABLE saved_searches ADD COLUMN sent_date TEXT;

-- key_updated_at: the server's time of the wrapped key, as it last gave it. Opaque.
--
-- key_damaged: the password was changed while the sync key didn't open here, so the server's
-- wrapped key still opens only with a password from before.
--
-- joining: 'pull' while a device that had notes from before is still to compare them with the
-- account, and none once that is done.
--
-- password_elsewhere: the wrapped key opens with another password than this vault, as far as this
-- device knows: it joined with that, or another device changed it before this one's change was sent.
-- It's there until the two are the same. password_told: the user has been told of it.
ALTER TABLE sealed_sync ADD COLUMN key_updated_at TEXT;
ALTER TABLE sealed_sync ADD COLUMN key_damaged INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sealed_sync ADD COLUMN joining TEXT;
ALTER TABLE sealed_sync ADD COLUMN password_elsewhere INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sealed_sync ADD COLUMN password_told INTEGER NOT NULL DEFAULT 0;

-- key_trouble: more about such a wrapped key, as a check at unlock found it: 'cannotOpen' with this
-- vault's password, or 'damaged', so that no password opens it. None if it was changed elsewhere.
ALTER TABLE sealed_sync ADD COLUMN key_trouble TEXT;

-- brought: the pull of a device that joins had something under this id, so it's no item that the
-- server lacks
ALTER TABLE notes ADD COLUMN brought INTEGER NOT NULL DEFAULT 0;
ALTER TABLE saved_searches ADD COLUMN brought INTEGER NOT NULL DEFAULT 0;

-- missing_hash: the content_hash under which an item goes up only because the server lacks it. For as
-- long as it has that one, nobody has edited it, and a deletion made meanwhile wins.
ALTER TABLE notes ADD COLUMN missing_hash TEXT;
ALTER TABLE saved_searches ADD COLUMN missing_hash TEXT;

-- lost_hash: the same one, if this account's server had accepted that very state. If a deletion takes
-- the note before it's there again, its user is told that the server lost it.
ALTER TABLE notes ADD COLUMN lost_hash TEXT;

-- twofold_token: the other side's token of a conflict, if this side got a new one because of it. Version 1
-- had given two states that one, so a server whose chain has it needn't know the other side's. It stays
-- with the note, as joining ends such a conflict and raises it again.
ALTER TABLE notes ADD COLUMN twofold_token TEXT;

-- What is known of each account, by its user id, whether or not this device is connected to it
-- now. It stays when the device leaves, and is in no backup. generation: the highest that this
-- device ever opened or wrote a key for, so that a server put back to before it is noticed, or 1
-- if it has only heard that the account is sealed. joined: this device has once joined it.
CREATE TABLE sealed_accounts (
    user_id TEXT PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    joined INTEGER NOT NULL DEFAULT 0
);

-- A sync key wrapped with a password that the server hasn't got yet, as the server is to hold it:
-- of the account's key and, until it's joined with, of a key that is to be the account's.
-- key_updated_at: the wrapped key that it may take the place of, or none if any.
CREATE TABLE owed_keys (
    generation INTEGER NOT NULL,
    key_id TEXT NOT NULL,
    wrapped_key TEXT NOT NULL,
    key_updated_at TEXT,
    PRIMARY KEY (generation, key_id)
);

-- Hashes of the last 20 wrapped keys that this device made, each stored before it's sent, so that
-- it knows its own on the server, and the vault that each is for. Only of those that were made with
-- this vault's own password. Not the texts: they'd open with passwords that were given up.
CREATE TABLE own_wrappings (
    number INTEGER PRIMARY KEY AUTOINCREMENT,
    generation INTEGER NOT NULL,
    key_id TEXT NOT NULL,
    hash TEXT NOT NULL
);

-- A key that isn't the account's yet, stored before anything is sent under it, and the move that
-- it's for. sync_key is ciphertext under the vault's master key. purpose: 'first' for an empty
-- account's first key, which takes no move, 'upgrade' or 'replace'. cursor: how far the copy in
-- use has been read and sent, empty for not at all. commit_sent: a commit of it went out, and
-- nothing has said since that it wasn't made.
CREATE TABLE pending_key (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    user_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    sync_key TEXT NOT NULL,
    key_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    move_id TEXT,
    cursor TEXT NOT NULL DEFAULT '',
    commit_sent INTEGER NOT NULL DEFAULT 0
);

-- What the user has answered about an account, by its user id, for as long as the question stands.
-- offer_put_off: the upgrade is for later, and is offered in Settings only. is_paused: nothing is
-- uploaded to the emptied account. move_stopped: a move waits until they go on with it themselves.
CREATE TABLE account_answers (
    user_id TEXT PRIMARY KEY NOT NULL,
    offer_put_off INTEGER NOT NULL DEFAULT 0,
    is_paused INTEGER NOT NULL DEFAULT 0,
    move_stopped INTEGER NOT NULL DEFAULT 0
);

-- What that move has read: each item by its name, and each file under the kind 'file'. Named before
-- it's sent, so the new copy has nothing that isn't here. state: 'named' is all that is known of it
-- yet, 'taken' by the server, 'absent' from the account, or 'left', as it can't be converted.
--
-- note_id: the note that a version or a file belongs to. rev: what the new copy has of it. size: as
-- the server counts it. gone: it's a deletion. reason, field: why it's left, and what of it is to
-- blame. has_earlier: the new copy has an earlier state of it. entry: a hash of it as the server sent
-- it, which is what the user agrees to leave behind. about: its title and date, as ciphertext under
-- the vault's master key.
--
-- can_copy: a note that could be kept under other ids. copied_to: the note that was made of it, or of
-- a version's note. copied_from: the entry that this note is a copy of. copied_as: a hash of this note
-- as it was stored, which it has no longer once somebody has changed it.
CREATE TABLE move_items (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    state TEXT NOT NULL,
    note_id TEXT,
    rev TEXT,
    size INTEGER,
    gone INTEGER NOT NULL DEFAULT 0,
    reason TEXT,
    field TEXT,
    has_earlier INTEGER NOT NULL DEFAULT 0,
    entry TEXT,
    about TEXT,
    can_copy INTEGER NOT NULL DEFAULT 0,
    copied_to TEXT,
    copied_from TEXT,
    copied_as TEXT,
    PRIMARY KEY (kind, id)
);
CREATE INDEX idx_move_items_state ON move_items(state);

INSERT INTO schema_version (version, applied_at) VALUES (28, datetime('now'));
