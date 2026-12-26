-- Payroof schema.
--
-- Conventions
--   * Timestamps are Unix seconds (INTEGER). Amounts are decimal strings (they exceed 64 bits).
--   * Every hot query is served by an index named below; tests/query_plans.rs asserts it with
--     EXPLAIN QUERY PLAN, so an index that stops being used fails the build.
--   * Payroof is not an archive: unpaid addresses, transfers and deliveries are deleted by
--     src/maintenance when nothing can need them; the index each cleanup walks is marked "(prune)".
--   * Big tables use the small integer id of a chain, not its CAIP-2 name.

-- ---------------------------------------------------------------------------------------------
-- Chains
-- ---------------------------------------------------------------------------------------------

CREATE TABLE chain_state (
    id              INTEGER PRIMARY KEY,
    chain           TEXT    NOT NULL UNIQUE,
    -- First block ever scanned and the next one to scan; NULL until the start height is saved.
    start_height    INTEGER,
    next_height     INTEGER,
    -- Highest block that is `confirmations` deep, and its timestamp; both only ever grow.
    final_height    INTEGER,
    final_time      INTEGER,
    healthy         INTEGER NOT NULL DEFAULT 0 CHECK (healthy IN (0, 1)),
    -- The CREATE2 factory verified on chain: the only one new terms may use.
    create2_factory BLOB    CHECK (length(create2_factory) = 20),
    -- Whether every address record is watched on this chain, and the last record done.
    backfill_next   INTEGER NOT NULL DEFAULT 0,
    backfilled      INTEGER NOT NULL DEFAULT 0 CHECK (backfilled IN (0, 1))
);

-- Hashes and times of recently scanned blocks, to detect reorgs; only the newest are kept.
CREATE TABLE chain_blocks (
    chain_id    INTEGER NOT NULL REFERENCES chain_state (id),
    height      INTEGER NOT NULL,
    hash        TEXT    NOT NULL,
    parent_hash TEXT    NOT NULL,
    time        INTEGER NOT NULL,
    PRIMARY KEY (chain_id, height)
) WITHOUT ROWID;

-- ---------------------------------------------------------------------------------------------
-- Projects and access credentials
-- ---------------------------------------------------------------------------------------------

CREATE TABLE projects (
    id                  INTEGER PRIMARY KEY,
    public_id           TEXT    NOT NULL UNIQUE,
    name                TEXT    NOT NULL,
    -- Ed25519 key that can recover access; one key owns at most one project.
    recovery_public_key BLOB    NOT NULL UNIQUE CHECK (length(recovery_public_key) = 32),
    -- How addresses are made: which of the two tables below has the project's row.
    address_source      TEXT    NOT NULL CHECK (address_source IN ('bip32', 'create2')),
    -- Indexes are never reused, so every address the project ever had is below this.
    next_address_index  INTEGER NOT NULL DEFAULT 0
                        CHECK (next_address_index BETWEEN 0 AND 2147483648),
    next_paid_sequence  INTEGER NOT NULL DEFAULT 1,
    -- Unpaid addresses still watched (state 0), and permanent ones (state 2).
    unpaid              INTEGER NOT NULL DEFAULT 0 CHECK (unpaid >= 0),
    permanent           INTEGER NOT NULL DEFAULT 0 CHECK (permanent >= 0),
    created_at          INTEGER NOT NULL
);

CREATE TABLE bip32_projects (
    project_id INTEGER PRIMARY KEY REFERENCES projects (id),
    xpub       TEXT    NOT NULL,
    -- Chain code and public key: an xpub with other metadata is still the same key.
    material   BLOB    NOT NULL UNIQUE CHECK (length(material) = 65)
);

CREATE TABLE create2_projects (
    project_id INTEGER PRIMARY KEY REFERENCES projects (id),
    namespace  BLOB    NOT NULL UNIQUE CHECK (length(namespace) = 32),
    merchant   BLOB    NOT NULL CHECK (length(merchant) = 20)
);

-- The terms of index i on a chain are those of the range with the highest from_index <= i.
-- The hash commits to the project's merchant and to the fee.
CREATE TABLE create2_terms (
    project_id     INTEGER NOT NULL REFERENCES projects (id),
    chain_id       INTEGER NOT NULL REFERENCES chain_state (id),
    from_index     INTEGER NOT NULL,
    factory        BLOB    NOT NULL CHECK (length(factory) = 20),
    init_code_hash BLOB    NOT NULL CHECK (length(init_code_hash) = 32),
    fee_recipient  BLOB    CHECK (length(fee_recipient) = 20),
    fee_bps        INTEGER NOT NULL CHECK (fee_bps BETWEEN 0 AND 500),
    CHECK ((fee_bps = 0) = (fee_recipient IS NULL)),
    PRIMARY KEY (project_id, chain_id, from_index)
) WITHOUT ROWID;

CREATE TABLE access (
    id               TEXT    PRIMARY KEY,
    project_id       INTEGER NOT NULL REFERENCES projects (id),
    -- SHA-256 of the bearer token; the token itself is never stored.
    secret_hash      BLOB    NOT NULL UNIQUE CHECK (length(secret_hash) = 32),
    name             TEXT    NOT NULL,
    permissions_json TEXT    NOT NULL,
    created_at       INTEGER NOT NULL,
    revoked_at       INTEGER
);
-- A project's live credentials in listing order; also counts them for the per-project cap.
CREATE INDEX access_live ON access (project_id, created_at, id) WHERE revoked_at IS NULL;
-- (prune) Revoked credentials are deleted after a retention period.
CREATE INDEX access_revoked ON access (revoked_at) WHERE revoked_at IS NOT NULL;

-- One-time invitation codes that were spent.
CREATE TABLE used_invites (
    code_hash  BLOB    PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects (id),
    used_at    INTEGER NOT NULL
) WITHOUT ROWID;

-- ---------------------------------------------------------------------------------------------
-- Address records
-- ---------------------------------------------------------------------------------------------

-- The address itself is not stored: it follows from the index and the project's public keys.
CREATE TABLE addresses (
    id             INTEGER PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects (id),
    address_index  INTEGER NOT NULL CHECK (address_index BETWEEN 0 AND 2147483647),
    reference      TEXT    NOT NULL,
    -- 0 unpaid, 1 unpaid and expired (awaiting deletion), 2 permanent.
    state          INTEGER NOT NULL DEFAULT 0 CHECK (state IN (0, 1, 2)),
    watch_until    INTEGER,
    -- Transfer rows of this record; it is not deleted while there are any.
    open_transfers INTEGER NOT NULL DEFAULT 0 CHECK (open_transfers >= 0),
    CHECK ((state = 2) = (watch_until IS NULL)),
    UNIQUE (project_id, reference)
);
-- (prune) Records to expire.
CREATE INDEX address_active ON addresses (watch_until) WHERE state = 0;
-- (prune) Records to delete. Rows blocked by a transfer are not in it, so they cannot starve it.
CREATE INDEX address_expired ON addresses (watch_until) WHERE state = 1 AND open_transfers = 0;

-- Every distinct address of every record: the scanner's lookup. Deleting a record derives its
-- addresses again instead of keeping a second index.
CREATE TABLE watched (
    address   BLOB    PRIMARY KEY CHECK (length(address) = 20),
    record_id INTEGER NOT NULL
) WITHOUT ROWID;

-- Where a project was paid: one row per (index, chain), in the order it happened.
CREATE TABLE paid_addresses (
    project_id    INTEGER NOT NULL REFERENCES projects (id),
    seq           INTEGER NOT NULL,
    chain_id      INTEGER NOT NULL REFERENCES chain_state (id),
    address_index INTEGER NOT NULL,
    PRIMARY KEY (project_id, seq),
    UNIQUE (project_id, address_index, chain_id)
) WITHOUT ROWID;

-- One row, changed in the transaction that changes the rows it counts.
CREATE TABLE server_counters (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    -- Unpaid records, expired ones included.
    unpaid    INTEGER NOT NULL CHECK (unpaid >= 0),
    expired   INTEGER NOT NULL CHECK (expired >= 0),
    permanent INTEGER NOT NULL CHECK (permanent >= 0)
);
INSERT INTO server_counters (id, unpaid, expired, permanent) VALUES (1, 0, 0, 0);

CREATE TRIGGER immutable_project
    BEFORE UPDATE OF public_id, name, recovery_public_key, address_source ON projects
BEGIN SELECT RAISE(ABORT, 'immutable_project'); END;
CREATE TRIGGER immutable_bip32_project BEFORE UPDATE ON bip32_projects
BEGIN SELECT RAISE(ABORT, 'immutable_bip32_project'); END;
CREATE TRIGGER immutable_create2_project BEFORE UPDATE ON create2_projects
BEGIN SELECT RAISE(ABORT, 'immutable_create2_project'); END;
CREATE TRIGGER immutable_terms BEFORE UPDATE ON create2_terms
BEGIN SELECT RAISE(ABORT, 'immutable_terms'); END;
CREATE TRIGGER permanent_terms BEFORE DELETE ON create2_terms
BEGIN SELECT RAISE(ABORT, 'immutable_terms'); END;
CREATE TRIGGER immutable_permissions BEFORE UPDATE OF permissions_json, project_id, secret_hash ON access
BEGIN SELECT RAISE(ABORT, 'immutable_access'); END;
CREATE TRIGGER immutable_address BEFORE UPDATE OF project_id, address_index, reference ON addresses
BEGIN SELECT RAISE(ABORT, 'immutable_address'); END;

-- ---------------------------------------------------------------------------------------------
-- Short-lived public flows and abuse controls (all pruned by expiry)
-- ---------------------------------------------------------------------------------------------

CREATE TABLE pairings (
    id_hash          BLOB    PRIMARY KEY,
    poll_hash        BLOB    NOT NULL,
    name             TEXT    NOT NULL,
    permissions_json TEXT    NOT NULL,
    status           TEXT    NOT NULL CHECK (status IN ('pending', 'approved', 'consumed')),
    project_id       INTEGER REFERENCES projects (id),
    approver         TEXT    REFERENCES access (id),
    expires_at       INTEGER NOT NULL,
    last_poll        INTEGER NOT NULL DEFAULT 0
);
-- (prune) and the capacity count of live pairings.
CREATE INDEX pairing_expiry ON pairings (expires_at);
-- Foreign-key lookups when a revoked credential is deleted.
CREATE INDEX pairing_approver ON pairings (approver) WHERE approver IS NOT NULL;

CREATE TABLE recovery_challenges (
    id_hash    BLOB    PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects (id),
    challenge  TEXT    NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
);
CREATE INDEX recovery_expiry ON recovery_challenges (expires_at); -- (prune)

-- Proof-of-work solutions that were already accepted.
CREATE TABLE altcha_replay (
    fingerprint BLOB    PRIMARY KEY,
    purpose     TEXT    NOT NULL,
    expires_at  INTEGER NOT NULL
);
CREATE INDEX altcha_expiry ON altcha_replay (expires_at); -- (prune)

-- ---------------------------------------------------------------------------------------------
-- Transfers
-- ---------------------------------------------------------------------------------------------

CREATE TABLE transfers (
    id             TEXT    PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects (id),
    record_id      INTEGER NOT NULL REFERENCES addresses (id),
    chain_id       INTEGER NOT NULL REFERENCES chain_state (id),
    asset          TEXT    NOT NULL,
    -- Receiving address and payer (ERC-20 Transfer topic 1, or the transaction's `from`).
    address        TEXT    NOT NULL,
    sender         TEXT    NOT NULL,
    transaction_id TEXT    NOT NULL,
    -- Log index for tokens, -1 for a native transfer.
    event_index    INTEGER NOT NULL,
    amount         TEXT    NOT NULL,
    state          TEXT    NOT NULL CHECK (state IN ('seen', 'confirmed', 'orphaned')),
    block_height   INTEGER NOT NULL,
    block_hash     TEXT    NOT NULL,
    block_time     INTEGER NOT NULL,
    orphaned_at    INTEGER,
    CHECK ((state = 'orphaned') = (orphaned_at IS NOT NULL)),
    UNIQUE (project_id, chain_id, transaction_id, event_index, asset, address)
);
-- Confirmation, rewind and (prune): unconfirmed, confirmed and orphaned rows by height.
CREATE INDEX transfer_scan ON transfers (chain_id, state, block_height);
-- Foreign-key lookups when an address record is deleted.
CREATE INDEX transfer_record ON transfers (record_id);

-- One row per state change of a transfer (seen -> orphaned -> seen -> confirmed ...).
CREATE TABLE transfer_events (
    id           TEXT    PRIMARY KEY,
    transfer_id  TEXT    NOT NULL REFERENCES transfers (id),
    event        TEXT    NOT NULL CHECK (event IN ('seen', 'confirmed', 'orphaned')),
    -- The exact webhook body, so a retry sends byte-for-byte what the first attempt sent.
    payload_json TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
);
CREATE INDEX transfer_event_transfer ON transfer_events (transfer_id);
CREATE INDEX transfer_event_age ON transfer_events (created_at); -- (prune)

-- ---------------------------------------------------------------------------------------------
-- Webhooks
-- ---------------------------------------------------------------------------------------------

CREATE TABLE webhooks (
    id                TEXT    PRIMARY KEY,
    project_id        INTEGER NOT NULL REFERENCES projects (id),
    url               TEXT    NOT NULL,
    events_json       TEXT    NOT NULL,
    secret_ciphertext TEXT    NOT NULL,
    created_at        INTEGER NOT NULL,
    -- When the worker should look at this receiver next: the earliest due delivery, but not
    -- before `paused_until`. NULL while nothing is queued.
    next_attempt_at   INTEGER,
    -- Different deliveries that found the receiver unavailable since the last success.
    failures          INTEGER NOT NULL DEFAULT 0,
    paused_until      INTEGER,
    last_failed       INTEGER
);
CREATE INDEX webhook_project ON webhooks (project_id);
-- The delivery worker's "which receivers are due" query. Idle receivers are not indexed.
CREATE INDEX webhook_due ON webhooks (next_attempt_at) WHERE next_attempt_at IS NOT NULL;

-- One row per (receiver, event). Deliveries of one transfer to one receiver are sent in `id`
-- order: only the oldest unfinished one of such a pair has `next_attempt_at`.
CREATE TABLE webhook_deliveries (
    id              INTEGER PRIMARY KEY,
    webhook_id      TEXT    NOT NULL REFERENCES webhooks (id) ON DELETE CASCADE,
    event_id        TEXT    NOT NULL REFERENCES transfer_events (id),
    -- Denormalised from the event so retraction and ordering queries need no join.
    transfer_id     TEXT    NOT NULL,
    event           TEXT    NOT NULL CHECK (event IN ('seen', 'confirmed', 'orphaned')),
    -- Counted before the request is sent: a crash still means "may have been received".
    attempts        INTEGER NOT NULL DEFAULT 0,
    attempted_at    INTEGER,
    -- The last failure was the receiver being unavailable rather than refusing this event.
    unavailable     INTEGER NOT NULL DEFAULT 0 CHECK (unavailable IN (0, 1)),
    -- The time the event was created; a delivery expires a fixed time after it.
    created_at      INTEGER NOT NULL,
    next_attempt_at INTEGER,
    -- Delivered (2xx). A delivery is finished once sent_at or failed_at is set.
    sent_at         INTEGER,
    -- Given up: too old, or unreadable. It no longer blocks later deliveries.
    failed_at       INTEGER,
    last_status     INTEGER,
    UNIQUE (webhook_id, event_id)
);
-- A receiver's due deliveries, least recently tried first.
CREATE INDEX delivery_due ON webhook_deliveries (webhook_id, next_attempt_at, id)
    WHERE next_attempt_at IS NOT NULL;
-- Ordering within (receiver, transfer), retraction and cleanup of a transfer.
CREATE INDEX delivery_transfer ON webhook_deliveries (transfer_id, webhook_id, id);
-- (prune) Finished rows that aged out, and pending rows that expired.
CREATE INDEX delivery_finished ON webhook_deliveries (created_at)
    WHERE sent_at IS NOT NULL OR failed_at IS NOT NULL;
CREATE INDEX delivery_pending ON webhook_deliveries (created_at)
    WHERE sent_at IS NULL AND failed_at IS NULL;
-- Foreign-key lookups when an old event is deleted.
CREATE INDEX delivery_event ON webhook_deliveries (event_id);

-- ---------------------------------------------------------------------------------------------
-- Worker health, read by /readyz
-- ---------------------------------------------------------------------------------------------

CREATE TABLE worker_state (
    name      TEXT    PRIMARY KEY,
    healthy   INTEGER NOT NULL CHECK (healthy IN (0, 1)),
    heartbeat INTEGER NOT NULL
);
