-- Reverse of 0025_pre_v1_data_model.sql.
-- Restores pending_receipt.photo_id NOT NULL and drops claim_client, receipt_file,
-- and the trip-pack columns. Run this before down/0024_manual_receipt_details.sql.
-- Refuses when a pending receipt has no photo id, so those rows are not dropped.
-- Also removes ledger version 25.

PRAGMA foreign_keys=OFF;

DROP TRIGGER IF EXISTS _mig25_down_abort;
DROP TABLE IF EXISTS _mig25_down_guard;

CREATE TEMP TABLE _mig25_down_guard (n INTEGER NOT NULL);
CREATE TEMP TRIGGER _mig25_down_abort
BEFORE INSERT ON _mig25_down_guard
WHEN NEW.n != 0
BEGIN
    SELECT RAISE(ABORT, 'down refused: a pending_receipt has no photo_id');
END;
INSERT INTO _mig25_down_guard (n)
SELECT COUNT(*) FROM pending_receipt WHERE photo_id IS NULL;

DROP TABLE IF EXISTS receipt_file;

CREATE TABLE pending_receipt_old (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    photo_id TEXT NOT NULL,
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
    detail_source TEXT NOT NULL DEFAULT 'ocr'
);

INSERT INTO pending_receipt_old (
    id, photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
    created_at, updated_at, claim_flags, extracted_supplier, flagged_for_review,
    account_scope, payment_kind, source, claim_pack_id, claim_pack_id_2, ocr_text,
    detail_source
)
SELECT
    id, photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
    created_at, updated_at, claim_flags, extracted_supplier, flagged_for_review,
    account_scope, payment_kind, source, claim_pack_id, claim_pack_id_2, ocr_text,
    detail_source
FROM pending_receipt;

DROP TABLE pending_receipt;
ALTER TABLE pending_receipt_old RENAME TO pending_receipt;

DELETE FROM sqlite_sequence WHERE name IN ('pending_receipt', 'pending_receipt_old');
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'pending_receipt', IFNULL(MAX(id), 0) FROM pending_receipt;

CREATE UNIQUE INDEX idx_pending_receipt_photo_unique ON pending_receipt(photo_id);
CREATE INDEX idx_pending_receipt_photo ON pending_receipt(photo_id);
CREATE INDEX idx_pending_receipt_status ON pending_receipt(status);

ALTER TABLE claim_pack DROP COLUMN status;
ALTER TABLE claim_pack DROP COLUMN label;
ALTER TABLE claim_pack DROP COLUMN trip_end;
ALTER TABLE claim_pack DROP COLUMN trip_start;
ALTER TABLE claim_pack DROP COLUMN client_id;
ALTER TABLE claim_pack DROP COLUMN kind;

DROP TABLE IF EXISTS claim_client;

DROP TRIGGER IF EXISTS _mig25_down_abort;
DROP TABLE IF EXISTS _mig25_down_guard;

DELETE FROM _sqlx_migrations WHERE version = 25;

PRAGMA foreign_keys=ON;
