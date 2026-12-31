-- unrecorded: how many more items from the server couldn't be verified than unverified_items has
-- room for, since the last pull from the beginning was begun.
ALTER TABLE sealed_sync ADD COLUMN unrecorded INTEGER NOT NULL DEFAULT 0;

INSERT INTO schema_version (version, applied_at) VALUES (28, datetime('now'));
