-- unrecorded: how many more items from the server couldn't be verified than unverified_items has
-- room for, since the last pull from the beginning was begun.
ALTER TABLE sealed_sync ADD COLUMN unrecorded INTEGER NOT NULL DEFAULT 0;

-- sent_date: modifiedAt as the server wrote it, of an item without a hash of its own, where the
-- way this device writes that date would make another token than the other devices make.
ALTER TABLE notes ADD COLUMN sent_date TEXT;
ALTER TABLE saved_searches ADD COLUMN sent_date TEXT;

INSERT INTO schema_version (version, applied_at) VALUES (28, datetime('now'));
