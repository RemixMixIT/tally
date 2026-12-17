-- Reverse of 0026_claim_choice.sql.
-- Restores the party check to RemixMix and Client-X.
-- Refuses when a pack party is Cencora, so those rows are not rewritten or dropped.
-- Run this before down/0025_pre_v1_data_model.sql. Also removes ledger version 26.

PRAGMA foreign_keys=OFF;

DROP TRIGGER IF EXISTS _mig26_down_abort;
DROP TABLE IF EXISTS _mig26_down_guard;

CREATE TEMP TABLE _mig26_down_guard (n INTEGER NOT NULL);
CREATE TEMP TRIGGER _mig26_down_abort
BEFORE INSERT ON _mig26_down_guard
WHEN NEW.n != 0
BEGIN
    SELECT RAISE(ABORT, 'down refused: a claim pack party is Cencora');
END;
INSERT INTO _mig26_down_guard (n)
SELECT COUNT(*) FROM claim_pack WHERE party = 'Cencora';

CREATE TABLE claim_pack_b22_down (
    id TEXT PRIMARY KEY,
    party TEXT NOT NULL CHECK (party IN ('RemixMix', 'Client-X')),
    created_at INTEGER NOT NULL,
    kind TEXT NOT NULL DEFAULT 'standard' CHECK (kind IN ('standard', 'trip')),
    client_id INTEGER REFERENCES claim_client(id) ON DELETE SET NULL,
    trip_start TEXT,
    trip_end TEXT,
    label TEXT,
    status TEXT NOT NULL DEFAULT 'final' CHECK (status IN ('draft', 'final'))
);

INSERT INTO claim_pack_b22_down (
    id, party, created_at, kind, client_id, trip_start, trip_end, label, status
)
SELECT id, party, created_at, kind, client_id, trip_start, trip_end, label, status
FROM claim_pack;

DROP TABLE claim_pack;
ALTER TABLE claim_pack_b22_down RENAME TO claim_pack;

DELETE FROM _sqlx_migrations WHERE version = 26;
