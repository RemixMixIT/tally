-- B22. Allow a Cencora claim pack alongside RemixMix and the stored Client-X party.
-- Existing Client-X rows are copied unchanged. Reversible while no Cencora row exists.

PRAGMA foreign_keys=OFF;

CREATE TABLE claim_pack_b22 (
    id TEXT PRIMARY KEY,
    party TEXT NOT NULL CHECK (party IN ('RemixMix', 'Client-X', 'Cencora')),
    created_at INTEGER NOT NULL,
    kind TEXT NOT NULL DEFAULT 'standard' CHECK (kind IN ('standard', 'trip')),
    client_id INTEGER REFERENCES claim_client(id) ON DELETE SET NULL,
    trip_start TEXT,
    trip_end TEXT,
    label TEXT,
    status TEXT NOT NULL DEFAULT 'final' CHECK (status IN ('draft', 'final'))
);

INSERT INTO claim_pack_b22 (
    id, party, created_at, kind, client_id, trip_start, trip_end, label, status
)
SELECT id, party, created_at, kind, client_id, trip_start, trip_end, label, status
FROM claim_pack;

DROP TABLE claim_pack;
ALTER TABLE claim_pack_b22 RENAME TO claim_pack;
