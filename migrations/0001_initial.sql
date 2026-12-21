-- Payroof schema.
--
-- Conventions
--   * Timestamps are Unix seconds (INTEGER). Amounts are decimal strings (they exceed 64 bits).
--   * Every hot query is served by an index named below; tests/query_plans.rs asserts it with
--     EXPLAIN QUERY PLAN, so an index that stops being used fails the build.
--   * Tables that grow for as long as the service runs are pruned by src/maintenance.rs; the
--     index each prune statement walks is marked "(prune)".
--   * Indexes on rows that are mostly "done" are partial, so they only hold the working set.

-- ---------------------------------------------------------------------------------------------
-- Projects, watch roots, access credentials
-- ---------------------------------------------------------------------------------------------

CREATE TABLE projects (
    id                  INTEGER PRIMARY KEY,
    project             TEXT    NOT NULL,
    -- Ed25519 key that can recover access; one key owns at most one project.
    recovery_public_key BLOB    NOT NULL UNIQUE CHECK (length(recovery_public_key) = 32),
    -- Next BIP-32 child index to try; derivation indexes are never reused.
    next_address_index  INTEGER NOT NULL DEFAULT 0
                        CHECK (next_address_index BETWEEN 0 AND 2147483648),
    created_at          INTEGER NOT NULL
);

CREATE TABLE watch_roots (
    project_id    INTEGER PRIMARY KEY REFERENCES projects (id),
    root_json     TEXT    NOT NULL,
    fingerprint   TEXT    NOT NULL,
    -- Canonical identity of the extended key, so one root cannot back two projects.
    root_identity TEXT    NOT NULL UNIQUE
);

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

-- ---------------------------------------------------------------------------------------------
-- References: one unique address per reference
-- ---------------------------------------------------------------------------------------------

CREATE TABLE receive_mappings (
    id                 INTEGER PRIMARY KEY,
    project_id         INTEGER NOT NULL REFERENCES projects (id),
    reference          TEXT    NOT NULL,
    address_index      INTEGER NOT NULL CHECK (address_index BETWEEN 0 AND 2147483647),
    -- Lowercase 0x-prefixed address derived at address_index.
    address            TEXT    NOT NULL,
    -- Position among the project's references that received a confirmed payment (1, 2, ...).
    confirmed_sequence INTEGER,
    created_at         INTEGER NOT NULL,
    UNIQUE (project_id, reference),
    -- Also the order of `paths?scope=all` (address_index + 1 is the allocation sequence).
    UNIQUE (project_id, address_index)
);
-- The scanner's per-block lookup: which references own this address?
CREATE INDEX mapping_address ON receive_mappings (address);
-- Order of `paths?scope=confirmed`. Partial: unpaid references (the vast majority) are not indexed.
CREATE UNIQUE INDEX mapping_confirmed ON receive_mappings (project_id, confirmed_sequence)
    WHERE confirmed_sequence IS NOT NULL;

-- The identity of a reference and its address never changes.
CREATE TRIGGER immutable_project BEFORE UPDATE OF project, recovery_public_key ON projects
BEGIN SELECT RAISE(ABORT, 'immutable_project'); END;
CREATE TRIGGER immutable_permissions BEFORE UPDATE OF permissions_json, project_id, secret_hash ON access
BEGIN SELECT RAISE(ABORT, 'immutable_access'); END;
CREATE TRIGGER immutable_mapping
    BEFORE UPDATE OF project_id, reference, address_index, address ON receive_mappings
BEGIN SELECT RAISE(ABORT, 'immutable_mapping'); END;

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

-- Fixed-window request counters; `identity` is a hash, never an address or token.
CREATE TABLE rate_limits (
    identity   BLOB    NOT NULL,
    bucket     TEXT    NOT NULL,
    window     INTEGER NOT NULL,
    count      INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (identity, bucket, window)
);
CREATE INDEX rate_limit_expiry ON rate_limits (expires_at); -- (prune)

-- ---------------------------------------------------------------------------------------------
-- Scanning
-- ---------------------------------------------------------------------------------------------

CREATE TABLE chain_state (
    chain       TEXT    PRIMARY KEY,
    -- First block not scanned yet.
    next_height INTEGER NOT NULL,
    healthy     INTEGER NOT NULL DEFAULT 0 CHECK (healthy IN (0, 1)),
    -- Highest block whose confirmed movements are applied to `holdings` (it trails the scan by
    -- the chain's confirmation depth). Advanced in the transaction that applies them.
    holdings_height INTEGER NOT NULL DEFAULT -1
);

-- Hashes of recently scanned blocks, to detect reorgs; only the newest ones are kept.
CREATE TABLE chain_blocks (
    chain       TEXT    NOT NULL REFERENCES chain_state (chain),
    height      INTEGER NOT NULL,
    hash        TEXT    NOT NULL,
    parent_hash TEXT    NOT NULL,
    PRIMARY KEY (chain, height)
);

CREATE TABLE transfers (
    id             TEXT    PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects (id),
    mapping_id     INTEGER NOT NULL REFERENCES receive_mappings (id),
    chain          TEXT    NOT NULL,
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
    UNIQUE (project_id, chain, transaction_id, event_index, asset, address)
);
-- The scanner's per-block "which transfers are unconfirmed / confirmed above a height" queries.
CREATE INDEX transfer_scan ON transfers (chain, state, block_height);
-- A reference's transfers, in listing order.
CREATE INDEX transfer_mapping ON transfers (project_id, mapping_id, block_height, id);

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
-- Holdings: what the watched addresses hold, from confirmed movements only
-- ---------------------------------------------------------------------------------------------

-- Outgoing movements from a watched address, recorded in the block pass that sees them and
-- applied to `holdings` once the block is `confirmations` deep (the same moment incoming
-- transfers are). Rows stay for the newest blocks only (pruned with `chain_blocks`), so a reorg
-- below the applied height can be detected.
CREATE TABLE movements (
    id             INTEGER PRIMARY KEY,
    chain          TEXT    NOT NULL,
    block_height   INTEGER NOT NULL,
    mapping_id     INTEGER NOT NULL REFERENCES receive_mappings (id),
    asset          TEXT    NOT NULL,
    transaction_id TEXT    NOT NULL,
    -- Log index for tokens, -1 for a native transaction (value plus fee).
    event_index    INTEGER NOT NULL,
    -- Decimal string, like every amount.
    amount         TEXT    NOT NULL,
    UNIQUE (chain, transaction_id, event_index, asset, mapping_id)
);
-- Applying (heights above `holdings_height`), reorg checks and pruning all walk heights.
CREATE INDEX movement_height ON movements (chain, block_height);

-- One row per (address, asset) a confirmed movement touched. The balance is a 32-byte big-endian
-- blob (a uint256 at most; larger sums saturate and are flagged approximate): memcmp order of
-- equal-length blobs is numeric order, so the index below sorts by balance without parsing.
-- A decimal string would sort as text; two integer columns cannot hold 256 bits.
CREATE TABLE holdings (
    mapping_id    INTEGER NOT NULL REFERENCES receive_mappings (id),
    asset         TEXT    NOT NULL,
    -- Copied from the mapping (immutable) so the ranking index covers the listing's keys.
    project_id    INTEGER NOT NULL,
    address_index INTEGER NOT NULL,
    balance       BLOB    NOT NULL CHECK (length(balance) = 32),
    -- The balance was clamped at zero or saturated: it may be lower than the truth.
    approximate   INTEGER NOT NULL DEFAULT 0 CHECK (approximate IN (0, 1)),
    -- JSON array of the last distinct payers (at most 8), most recent first.
    payers_json   TEXT    NOT NULL DEFAULT '[]',
    PRIMARY KEY (mapping_id, asset)
) WITHOUT ROWID;
-- Addresses with funds, largest first: scanned backwards for `ORDER BY balance DESC,
-- address_index DESC`, keyset-paged by (balance, address_index). Empty addresses are not indexed.
CREATE INDEX holding_rank ON holdings (project_id, asset, balance, address_index)
    WHERE balance > zeroblob(32);

-- The per-asset aggregate of `holdings`, maintained with it, so totals are O(assets).
CREATE TABLE holding_totals (
    project_id INTEGER NOT NULL REFERENCES projects (id),
    asset      TEXT    NOT NULL,
    chain      TEXT    NOT NULL,
    -- Decimal string: sum of the balances.
    total      TEXT    NOT NULL,
    -- Addresses with a positive balance.
    addresses  INTEGER NOT NULL CHECK (addresses >= 0),
    PRIMARY KEY (project_id, asset)
) WITHOUT ROWID;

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
    -- Delivery schedule of the receiver as a whole: NULL while nothing is queued, otherwise the
    -- time the next attempt is due. Failures push it back for every queued delivery at once.
    next_attempt_at   INTEGER,
    -- Consecutive failed attempts; drives the back-off and resets on success.
    failures          INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX webhook_project ON webhooks (project_id);
-- The delivery worker's "which receivers are due" query. Idle receivers are not indexed.
CREATE INDEX webhook_due ON webhooks (next_attempt_at) WHERE next_attempt_at IS NOT NULL;

-- One row per (receiver, event). A receiver's deliveries are sent strictly in `id` order, one at
-- a time, so every transfer's events arrive in the order they happened.
CREATE TABLE webhook_deliveries (
    id          INTEGER PRIMARY KEY,
    webhook_id  TEXT    NOT NULL REFERENCES webhooks (id) ON DELETE CASCADE,
    event_id    TEXT    NOT NULL REFERENCES transfer_events (id),
    -- Denormalised from the event so retraction and ordering queries need no join.
    transfer_id TEXT    NOT NULL,
    event       TEXT    NOT NULL CHECK (event IN ('seen', 'confirmed', 'orphaned')),
    attempts    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL,
    -- Delivered (2xx). A delivery is finished once sent_at or failed_at is set.
    sent_at     INTEGER,
    -- Given up: too many attempts, too old, or unreadable. It no longer blocks later deliveries.
    failed_at   INTEGER,
    last_status INTEGER,
    UNIQUE (webhook_id, event_id)
);
-- The head of a receiver's queue (lowest id still pending).
CREATE INDEX delivery_pending ON webhook_deliveries (webhook_id, id)
    WHERE sent_at IS NULL AND failed_at IS NULL;
-- "Which receivers were told about this transfer?" when it is orphaned.
CREATE INDEX delivery_transfer ON webhook_deliveries (transfer_id, webhook_id, id);
-- (prune) Age-out of finished rows and abandonment of rows pending for too long.
CREATE INDEX delivery_age ON webhook_deliveries (created_at);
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
