-- no-transaction
-- transfer_events must accept 'orphaned' and drop UNIQUE(transfer_id,event): a transfer can be
-- seen, orphaned and seen again. SQLite cannot alter a CHECK or a UNIQUE, so the table is rebuilt
-- with the 12-step procedure (https://www.sqlite.org/lang_altertable.html#otheralter). It runs
-- outside sqlx's transaction because PRAGMA foreign_keys is a no-op inside one, and with
-- enforcement on, dropping the table webhook_deliveries references would fail or cascade.
PRAGMA foreign_keys=OFF;
BEGIN;
CREATE TABLE transfer_events_new (id TEXT PRIMARY KEY, transfer_id TEXT NOT NULL REFERENCES transfers(id), event TEXT NOT NULL CHECK(event IN ('seen','confirmed','orphaned')), payload_json TEXT NOT NULL, created_at INTEGER NOT NULL);
-- Ordered by rowid so the "latest seen event" of a transfer keeps its order.
INSERT INTO transfer_events_new(id,transfer_id,event,payload_json,created_at)
  SELECT id,transfer_id,event,payload_json,created_at FROM transfer_events ORDER BY rowid;
DROP TABLE transfer_events;
ALTER TABLE transfer_events_new RENAME TO transfer_events;
-- Replaces the index UNIQUE(transfer_id,event) provided: event lookups and foreign-key checks by transfer.
CREATE INDEX transfer_event_transfer ON transfer_events(transfer_id,event);
-- A reference's transfers, in listing order.
CREATE INDEX transfer_mapping ON transfers(project_id,mapping_id,block_height,id);
PRAGMA foreign_key_check;
COMMIT;
PRAGMA foreign_keys=ON;
