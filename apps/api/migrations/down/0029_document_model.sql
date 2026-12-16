-- Reverse of 0029_document_model.sql.
-- Drops the document and journal tables, the posting view, the Dividends flag,
-- and the category settings. Does not delete categories, users, or bank rows.

PRAGMA foreign_keys=OFF;

DROP VIEW IF EXISTS ledger_posting;

DROP TABLE IF EXISTS filing_event;
DROP TABLE IF EXISTS filing_job;
DROP TABLE IF EXISTS signed_file;
DROP TABLE IF EXISTS audit_event;
DROP TABLE IF EXISTS approval_event;
DROP TABLE IF EXISTS document_link;
DROP TABLE IF EXISTS document_version;
DROP TABLE IF EXISTS document;
DROP TABLE IF EXISTS dividend_pack;
DROP TABLE IF EXISTS journal_line;
DROP TABLE IF EXISTS journal;
DROP TABLE IF EXISTS document_type;

ALTER TABLE categories DROP COLUMN exclude_from_profit_reserves;

DELETE FROM settings WHERE key IN (
    'director_loan_category_id',
    'dividends_category_id',
    'journal_category_parent_id',
    'journal_category_name_prefix',
    'audit_chain_status',
    'audit_chain_checked_at'
);

DELETE FROM _sqlx_migrations WHERE version = 29;
