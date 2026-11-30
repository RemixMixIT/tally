-- Reverse of 0024_manual_receipt_details.sql. Drops the OCR text and the
-- manual/OCR source marker. Run this before down/0023_claim_packs.sql.
-- Also removes ledger version 24.

ALTER TABLE pending_receipt DROP COLUMN detail_source;
ALTER TABLE pending_receipt DROP COLUMN ocr_text;

DELETE FROM _sqlx_migrations WHERE version = 24;
