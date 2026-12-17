-- B13. Pre-v1 data model on SQLite/libSQL state.db.
-- Nullable Immich photo id, intake pointers, receipt files, manual-expense
-- columns, claim clients, and trip-pack columns.
-- source stays the adapter name. detail_source stays the ocr/manual flag.
-- payment_kind is not rewritten. Live values cash, account, and unknown stay valid.
-- No mailbox token and no Graph cursor is stored.
-- claim_pack_line already checks source_kind is exactly one of transaction or
-- pending_receipt. SQLite cannot foreign-key source_id to both tables, and
-- receipt_link stays TEXT NOT NULL (an empty string remains valid).
-- The runner turns foreign_keys off before this script and runs it in one transaction.

CREATE TEMP TABLE _mig25_counts (name TEXT PRIMARY KEY, n INTEGER NOT NULL);
CREATE TEMP TABLE _mig25_guard (n INTEGER NOT NULL);

CREATE TEMP TRIGGER _mig25_abort
BEFORE INSERT ON _mig25_guard
WHEN NEW.n != 0
BEGIN
    SELECT RAISE(ABORT, 'migration 25 row-count or integrity check failed');
END;

INSERT INTO _mig25_counts (name, n)
SELECT 'pending_receipt', COUNT(*) FROM pending_receipt
UNION ALL SELECT 'pending_immich', COUNT(*) FROM pending_receipt
    WHERE source = 'immich' AND photo_id IS NOT NULL
UNION ALL SELECT 'pending_photo', COUNT(*) FROM pending_receipt
    WHERE photo_id IS NOT NULL
UNION ALL SELECT 'transactions', COUNT(*) FROM transactions
UNION ALL SELECT 'tx_receipt_photo', COUNT(*) FROM transactions
    WHERE receipt_photo_id IS NOT NULL
UNION ALL SELECT 'tx_claim_flags', COUNT(*) FROM transactions
    WHERE claim_flags IS NOT NULL
UNION ALL SELECT 'tx_pack', COUNT(*) FROM transactions
    WHERE claim_pack_id IS NOT NULL
UNION ALL SELECT 'pr_claim_flags', COUNT(*) FROM pending_receipt
    WHERE claim_flags IS NOT NULL
UNION ALL SELECT 'pr_pack', COUNT(*) FROM pending_receipt
    WHERE claim_pack_id IS NOT NULL
UNION ALL SELECT 'claim_pack', COUNT(*) FROM claim_pack
UNION ALL SELECT 'claim_pack_line', COUNT(*) FROM claim_pack_line
UNION ALL SELECT 'director_classification', COUNT(*) FROM director_classification
UNION ALL SELECT 'integrity_before', CASE WHEN NOT EXISTS (
    SELECT 1 FROM pragma_integrity_check WHERE integrity_check != 'ok'
) THEN 0 ELSE 1 END;

INSERT INTO _mig25_guard (n)
SELECT n FROM _mig25_counts WHERE name = 'integrity_before';

CREATE TABLE claim_client (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    short_code TEXT,
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at INTEGER NOT NULL
);

ALTER TABLE claim_pack ADD COLUMN kind TEXT NOT NULL DEFAULT 'standard'
    CHECK (kind IN ('standard', 'trip'));
ALTER TABLE claim_pack ADD COLUMN client_id INTEGER REFERENCES claim_client(id) ON DELETE SET NULL;
ALTER TABLE claim_pack ADD COLUMN trip_start TEXT;
ALTER TABLE claim_pack ADD COLUMN trip_end TEXT;
ALTER TABLE claim_pack ADD COLUMN label TEXT;
ALTER TABLE claim_pack ADD COLUMN status TEXT NOT NULL DEFAULT 'final'
    CHECK (status IN ('draft', 'final'));

-- Empty here, so the pending_receipt rebuild below can reference it.
-- pending_receipt_id keeps its foreign key across the rename (same table name).
CREATE TABLE receipt_file (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pending_receipt_id INTEGER NOT NULL REFERENCES pending_receipt(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('eml', 'attachment', 'body_html', 'body_text')),
    filename TEXT,
    content_type TEXT,
    size_bytes INTEGER,
    sha256 TEXT NOT NULL UNIQUE,
    storage_path TEXT NOT NULL,
    is_primary INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    created_at INTEGER NOT NULL
);

CREATE INDEX idx_receipt_file_pending ON receipt_file(pending_receipt_id);
CREATE UNIQUE INDEX idx_receipt_file_one_primary
    ON receipt_file(pending_receipt_id) WHERE is_primary = 1;

CREATE TABLE pending_receipt_new (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id TEXT,
    extracted_amount INTEGER,
    extracted_date INTEGER,
    status TEXT NOT NULL DEFAULT 'unmatched' CHECK (status IN ('unmatched', 'matched', 'cash')),
    linked_transaction_id INTEGER REFERENCES transactions(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    claim_flags TEXT,
    extracted_supplier TEXT,
    flagged_for_review INTEGER NOT NULL DEFAULT 1,
    account_scope TEXT,
    payment_kind TEXT,
    source TEXT,
    claim_pack_id TEXT,
    claim_pack_id_2 TEXT,
    ocr_text TEXT,
    detail_source TEXT NOT NULL DEFAULT 'ocr',
    intake_item_id TEXT,
    intake_ref TEXT,
    email_subject TEXT,
    email_from TEXT,
    email_received_at INTEGER,
    primary_file_id INTEGER REFERENCES receipt_file(id) ON DELETE SET NULL,
    notes TEXT,
    currency TEXT NOT NULL DEFAULT 'GBP',
    original_amount_cents INTEGER,
    category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
    client_id INTEGER REFERENCES claim_client(id) ON DELETE SET NULL,
    voided_at INTEGER,
    void_reason TEXT,
    CHECK (
        source IS NULL
        OR (
            source IN ('immich', 'email', 'manual')
            AND (
                (source = 'immich' AND photo_id IS NOT NULL)
                OR (source = 'email' AND intake_ref IS NOT NULL)
                OR source = 'manual'
            )
        )
    )
);

INSERT INTO pending_receipt_new (
    id, photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
    created_at, updated_at, claim_flags, extracted_supplier, flagged_for_review,
    account_scope, payment_kind, source, claim_pack_id, claim_pack_id_2, ocr_text,
    detail_source, currency
)
SELECT
    id, photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
    created_at, updated_at, claim_flags, extracted_supplier, flagged_for_review,
    account_scope, payment_kind, source, claim_pack_id, claim_pack_id_2, ocr_text,
    detail_source, 'GBP'
FROM pending_receipt;

DROP TABLE pending_receipt;
ALTER TABLE pending_receipt_new RENAME TO pending_receipt;

DELETE FROM sqlite_sequence WHERE name IN ('pending_receipt', 'pending_receipt_new');
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'pending_receipt', IFNULL(MAX(id), 0) FROM pending_receipt;

CREATE UNIQUE INDEX idx_pending_receipt_photo_unique ON pending_receipt(photo_id);
CREATE INDEX idx_pending_receipt_photo ON pending_receipt(photo_id);
CREATE INDEX idx_pending_receipt_status ON pending_receipt(status);
CREATE UNIQUE INDEX idx_pending_receipt_intake_item
    ON pending_receipt(intake_item_id) WHERE intake_item_id IS NOT NULL;
CREATE UNIQUE INDEX idx_pending_receipt_intake_ref
    ON pending_receipt(intake_ref) WHERE intake_ref IS NOT NULL;

INSERT INTO _mig25_guard (n)
SELECT
    (SELECT CASE WHEN (SELECT COUNT(*) FROM pending_receipt)
        = (SELECT n FROM _mig25_counts WHERE name = 'pending_receipt') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM pending_receipt
        WHERE source = 'immich' AND photo_id IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'pending_immich') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM pending_receipt WHERE photo_id IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'pending_photo') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM transactions)
        = (SELECT n FROM _mig25_counts WHERE name = 'transactions') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM transactions WHERE receipt_photo_id IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'tx_receipt_photo') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM transactions WHERE claim_flags IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'tx_claim_flags') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM transactions WHERE claim_pack_id IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'tx_pack') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM pending_receipt WHERE claim_flags IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'pr_claim_flags') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM pending_receipt WHERE claim_pack_id IS NOT NULL)
        = (SELECT n FROM _mig25_counts WHERE name = 'pr_pack') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM claim_pack)
        = (SELECT n FROM _mig25_counts WHERE name = 'claim_pack') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM claim_pack_line)
        = (SELECT n FROM _mig25_counts WHERE name = 'claim_pack_line') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN (SELECT COUNT(*) FROM director_classification)
        = (SELECT n FROM _mig25_counts WHERE name = 'director_classification') THEN 0 ELSE 1 END)
  + (SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM pragma_integrity_check WHERE integrity_check != 'ok'
    ) THEN 0 ELSE 1 END)
  + (SELECT COUNT(*) FROM pragma_foreign_key_check);

DROP TRIGGER IF EXISTS _mig25_abort;
DROP TABLE IF EXISTS _mig25_guard;
DROP TABLE IF EXISTS _mig25_counts;
