-- Reverse of 0027_purpose.sql. Drops the purpose column only.
-- B22 claim_flags are left in place.

ALTER TABLE pending_receipt DROP COLUMN purpose;
ALTER TABLE transactions DROP COLUMN purpose;

DELETE FROM _sqlx_migrations WHERE version = 27;
