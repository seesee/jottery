-- Created in 001 as a debugging trail, and never written to or read by any
-- version of the server. It only cost a cascade check on every device deletion.

DROP INDEX IF EXISTS idx_sync_ops_client;
DROP INDEX IF EXISTS idx_sync_ops_timestamp;
DROP TABLE IF EXISTS sync_operations;
