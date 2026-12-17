-- C7. Widen document status with signed_outside, and record the voucher
-- amount check. Existing rows stay. No category is created.

ALTER TABLE document_version ADD COLUMN amount_unmatched INTEGER NOT NULL DEFAULT 0
    CHECK (amount_unmatched IN (0, 1));

PRAGMA foreign_keys=OFF;

CREATE TABLE document__c7 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (
        'pending', 'approved', 'withdrawn', 'revision_needed',
        'void_requested', 'voided', 'signed_outside'
    )),
    current_version_id INTEGER,
    replaces_document_id INTEGER
);

INSERT INTO document__c7 (
    id, created_by, created_at, status, current_version_id, replaces_document_id
)
SELECT id, created_by, created_at, status, current_version_id, replaces_document_id
FROM document;

DROP TRIGGER IF EXISTS document_no_delete;
DROP TRIGGER IF EXISTS document_guard;
DROP TABLE document;
ALTER TABLE document__c7 RENAME TO document;

CREATE INDEX IF NOT EXISTS document_status ON document(status);

UPDATE sqlite_sequence
SET seq = (SELECT MAX(id) FROM document)
WHERE name = 'document'
  AND (SELECT MAX(id) FROM document) IS NOT NULL;

CREATE TRIGGER document_no_delete
BEFORE DELETE ON document
BEGIN
    SELECT RAISE(ABORT, 'refused: document rows are kept');
END;

CREATE TRIGGER document_guard
BEFORE UPDATE ON document
WHEN OLD.id IS NOT NEW.id
    OR OLD.created_by IS NOT NEW.created_by
    OR OLD.created_at IS NOT NEW.created_at
    OR OLD.replaces_document_id IS NOT NEW.replaces_document_id
    OR (
        OLD.status != NEW.status
        AND NOT (
            (OLD.status = 'pending' AND NEW.status IN ('approved', 'withdrawn', 'revision_needed', 'signed_outside'))
            OR (OLD.status = 'revision_needed' AND NEW.status = 'pending')
            OR (OLD.status = 'approved' AND NEW.status = 'void_requested')
            OR (OLD.status = 'void_requested' AND NEW.status IN ('voided', 'approved'))
        )
    )
    OR (
        OLD.current_version_id IS NOT NEW.current_version_id
        AND NOT (
            (OLD.status = 'pending' AND NEW.status IN ('pending', 'signed_outside'))
            OR (OLD.status = 'revision_needed' AND NEW.status IN ('revision_needed', 'pending'))
        )
    )
    OR (
        OLD.status = NEW.status
        AND OLD.current_version_id IS NEW.current_version_id
    )
BEGIN
    SELECT RAISE(ABORT, 'refused: document change is not allowed');
END;
