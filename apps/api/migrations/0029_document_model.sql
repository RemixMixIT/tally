-- C2. Document approval and manual journals: tables, view stub, add-only triggers,
-- and the hash-chain columns. SHA-256 is computed in the app (audit_chain.rs);
-- SQLite has no SHA-256. The first row of each chain uses 64 zeros as prev_hash.
-- row_hash is the SHA-256 of a fixed canonical form of the row plus prev_hash.
-- Nothing here expires (NFR-03). Nothing is deleted (DA-19).
-- No category is inserted. Director Loan id 125 and Dividends id 129 already exist.
-- Dividends (id 129, child of RemixMix id 14) is equity: excluded from profit and reserves.

ALTER TABLE categories ADD COLUMN exclude_from_profit_reserves INTEGER NOT NULL DEFAULT 0
    CHECK (exclude_from_profit_reserves IN (0, 1));

UPDATE categories
SET exclude_from_profit_reserves = 1
WHERE id = 129
  AND parent_id = 14
  AND name = 'Business: Dividends';

INSERT INTO settings (key, value) VALUES
    ('director_loan_category_id', '125'),
    ('dividends_category_id', '129'),
    ('journal_category_parent_id', '14'),
    ('journal_category_name_prefix', 'Business: ');

CREATE TABLE document_type (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    code TEXT NOT NULL UNIQUE,
    folder_rule TEXT NOT NULL,
    proposes_journal INTEGER NOT NULL DEFAULT 0 CHECK (proposes_journal IN (0, 1)),
    journal_template TEXT,
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL,
    retired_at TEXT
);

CREATE TABLE dividend_pack (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_date TEXT NOT NULL,
    short_description TEXT NOT NULL,
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL
);

CREATE TABLE document (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (
        'pending', 'approved', 'withdrawn', 'revision_needed', 'void_requested', 'voided'
    )),
    current_version_id INTEGER,
    replaces_document_id INTEGER REFERENCES document(id)
);

CREATE TABLE document_version (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id INTEGER NOT NULL REFERENCES document(id),
    version_no INTEGER NOT NULL CHECK (version_no >= 1),
    type_id INTEGER NOT NULL REFERENCES document_type(id),
    description TEXT NOT NULL,
    document_date TEXT NOT NULL,
    dividend_pack_id INTEGER REFERENCES dividend_pack(id),
    original_filename TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    page_count INTEGER CHECK (page_count IS NULL OR page_count >= 1),
    storage_path TEXT NOT NULL,
    uploaded_by INTEGER REFERENCES users(id),
    uploaded_at TEXT NOT NULL,
    dividend_amount_pence INTEGER CHECK (dividend_amount_pence IS NULL OR dividend_amount_pence >= 0),
    settlement_method TEXT CHECK (
        settlement_method IS NULL
        OR settlement_method IN ('Credited to director''s loan', 'Paid in cash from Tide')
    ),
    UNIQUE (document_id, version_no)
);

CREATE TABLE audit_event (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq INTEGER NOT NULL UNIQUE CHECK (seq >= 1),
    event_type TEXT NOT NULL,
    actor_user_id INTEGER REFERENCES users(id),
    actor_name TEXT NOT NULL,
    target TEXT,
    reason TEXT,
    detail TEXT,
    at_utc TEXT NOT NULL,
    prev_hash TEXT NOT NULL CHECK (length(prev_hash) = 64 AND prev_hash NOT GLOB '*[^0-9a-f]*'),
    row_hash TEXT NOT NULL CHECK (length(row_hash) = 64 AND row_hash NOT GLOB '*[^0-9a-f]*')
);

CREATE TABLE signed_file (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id INTEGER NOT NULL REFERENCES document(id),
    version_id INTEGER NOT NULL REFERENCES document_version(id),
    kind TEXT NOT NULL CHECK (kind IN ('signed', 'void')),
    sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    storage_path TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE filing_job (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id INTEGER NOT NULL REFERENCES document(id),
    kind TEXT NOT NULL,
    target_folder TEXT NOT NULL,
    files TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'filed', 'failed')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    created_at TEXT NOT NULL
);

CREATE TABLE filing_event (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id INTEGER NOT NULL REFERENCES filing_job(id),
    attempt INTEGER NOT NULL CHECK (attempt >= 1),
    result TEXT NOT NULL,
    observed_sha256 TEXT CHECK (observed_sha256 IS NULL OR (length(observed_sha256) = 64 AND observed_sha256 NOT GLOB '*[^0-9a-f]*')),
    error TEXT,
    at_utc TEXT NOT NULL
);

CREATE TABLE journal (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    journal_date TEXT NOT NULL,
    narration TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'proposed' CHECK (status IN (
        'proposed', 'approved', 'withdrawn', 'rejected'
    )),
    source TEXT NOT NULL CHECK (source IN (
        'manual', 'document', 'void_reversal', 'reversal', 'backpost'
    )),
    prepared_by INTEGER REFERENCES users(id),
    prepared_at TEXT NOT NULL,
    document_version_id INTEGER REFERENCES document_version(id),
    reverses_journal_id INTEGER UNIQUE REFERENCES journal(id),
    revises_journal_id INTEGER REFERENCES journal(id)
);

CREATE TABLE journal_line (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    journal_id INTEGER NOT NULL REFERENCES journal(id),
    line_no INTEGER NOT NULL CHECK (line_no >= 1),
    category_id INTEGER NOT NULL REFERENCES categories(id),
    debit_pence INTEGER NOT NULL DEFAULT 0 CHECK (debit_pence >= 0),
    credit_pence INTEGER NOT NULL DEFAULT 0 CHECK (credit_pence >= 0),
    memo TEXT,
    UNIQUE (journal_id, line_no),
    CHECK (
        (debit_pence > 0 AND credit_pence = 0)
        OR (credit_pence > 0 AND debit_pence = 0)
    )
);

CREATE TABLE document_link (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    from_document_id INTEGER NOT NULL REFERENCES document(id),
    to_document_id INTEGER REFERENCES document(id),
    to_journal_id INTEGER REFERENCES journal(id),
    created_by INTEGER REFERENCES users(id),
    created_at TEXT NOT NULL,
    CHECK (
        (to_document_id IS NOT NULL AND to_journal_id IS NULL)
        OR (to_document_id IS NULL AND to_journal_id IS NOT NULL)
    )
);

CREATE TABLE approval_event (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq INTEGER NOT NULL UNIQUE CHECK (seq >= 1),
    event_type TEXT NOT NULL CHECK (event_type IN (
        'approve', 'void', 'import_signed_outside', 'journal_approve'
    )),
    document_id INTEGER REFERENCES document(id),
    version_id INTEGER REFERENCES document_version(id),
    journal_id INTEGER REFERENCES journal(id),
    original_sha256 TEXT CHECK (original_sha256 IS NULL OR (length(original_sha256) = 64 AND original_sha256 NOT GLOB '*[^0-9a-f]*')),
    signed_sha256 TEXT CHECK (signed_sha256 IS NULL OR (length(signed_sha256) = 64 AND signed_sha256 NOT GLOB '*[^0-9a-f]*')),
    stamped_body_sha256 TEXT CHECK (stamped_body_sha256 IS NULL OR (length(stamped_body_sha256) = 64 AND stamped_body_sha256 NOT GLOB '*[^0-9a-f]*')),
    void_copy_sha256 TEXT CHECK (void_copy_sha256 IS NULL OR (length(void_copy_sha256) = 64 AND void_copy_sha256 NOT GLOB '*[^0-9a-f]*')),
    approver_user_id INTEGER NOT NULL REFERENCES users(id),
    approver_name TEXT NOT NULL,
    auth_method TEXT NOT NULL,
    reason TEXT,
    approved_at_utc TEXT NOT NULL,
    prev_hash TEXT NOT NULL CHECK (length(prev_hash) = 64 AND prev_hash NOT GLOB '*[^0-9a-f]*'),
    row_hash TEXT NOT NULL CHECK (length(row_hash) = 64 AND row_hash NOT GLOB '*[^0-9a-f]*')
);

CREATE INDEX document_status ON document(status);
CREATE INDEX journal_status ON journal(status);
CREATE INDEX journal_line_journal ON journal_line(journal_id);
CREATE INDEX journal_line_category ON journal_line(category_id);
CREATE INDEX approval_event_document ON approval_event(document_id);

-- A document in a dividend pack is filed in the pack folder (C5). The rule stored
-- here is the folder when the document is not in a pack. Dividend vouchers are
-- always in a pack. Only the voucher proposes a journal: debit Dividends (id 129),
-- credit Director Loan (id 125), amount and date taken from the version.

INSERT INTO document_type (name, code, folder_rule, proposes_journal, journal_template, created_at) VALUES
    ('Board minutes', 'board_minutes', 'Board Minutes/<YYYY>/', 0, NULL, '2026-12-16T00:00:00Z'),
    ('Written resolutions', 'written_resolution', 'Board Minutes/<YYYY>/', 0, NULL, '2026-12-16T00:00:00Z'),
    (
        'Dividend vouchers',
        'dividend_voucher',
        'Dividends/<YYYY-MM-DD> <short description>/',
        1,
        '{"lines":[{"side":"debit","category_setting":"dividends_category_id"},{"side":"credit","category_setting":"director_loan_category_id"}],"amount_field":"dividend_amount_pence","date_field":"document_date","settlement_methods":["Credited to director''s loan","Paid in cash from Tide"]}',
        '2026-12-16T00:00:00Z'
    ),
    ('Interim and management accounts', 'management_accounts', 'Management Accounts/<YYYY-MM>/', 0, NULL, '2026-12-16T00:00:00Z'),
    ('Director''s loan statements', 'directors_loan_statement', 'Director Loan/<YYYY>/', 0, NULL, '2026-12-16T00:00:00Z');

-- Status may move only along the allowed path. Identity columns stay put.
-- current_version_id may change only while the document is still being prepared.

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
            (OLD.status = 'pending' AND NEW.status IN ('approved', 'withdrawn', 'revision_needed'))
            OR (OLD.status = 'revision_needed' AND NEW.status = 'pending')
            OR (OLD.status = 'approved' AND NEW.status = 'void_requested')
            OR (OLD.status = 'void_requested' AND NEW.status IN ('voided', 'approved'))
        )
    )
    OR (
        OLD.current_version_id IS NOT NEW.current_version_id
        AND NEW.status NOT IN ('pending', 'revision_needed')
    )
    OR (
        OLD.status = NEW.status
        AND OLD.current_version_id IS NEW.current_version_id
    )
BEGIN
    SELECT RAISE(ABORT, 'refused: document change is not allowed');
END;

CREATE TRIGGER document_type_no_delete
BEFORE DELETE ON document_type
BEGIN
    SELECT RAISE(ABORT, 'refused: document_type rows are kept');
END;

CREATE TRIGGER document_type_retire_only
BEFORE UPDATE ON document_type
WHEN OLD.id IS NOT NEW.id
    OR OLD.name IS NOT NEW.name
    OR OLD.code IS NOT NEW.code
    OR OLD.folder_rule IS NOT NEW.folder_rule
    OR OLD.proposes_journal IS NOT NEW.proposes_journal
    OR OLD.journal_template IS NOT NEW.journal_template
    OR OLD.created_by IS NOT NEW.created_by
    OR OLD.created_at IS NOT NEW.created_at
    OR OLD.retired_at IS NOT NULL
    OR NEW.retired_at IS NULL
BEGIN
    SELECT RAISE(ABORT, 'refused: document_type allows retire only');
END;

CREATE TRIGGER dividend_pack_no_delete
BEFORE DELETE ON dividend_pack
BEGIN
    SELECT RAISE(ABORT, 'refused: dividend_pack is add-only');
END;

CREATE TRIGGER dividend_pack_no_update
BEFORE UPDATE ON dividend_pack
BEGIN
    SELECT RAISE(ABORT, 'refused: dividend_pack is add-only');
END;

CREATE TRIGGER document_version_no_delete
BEFORE DELETE ON document_version
BEGIN
    SELECT RAISE(ABORT, 'refused: document_version is add-only');
END;

CREATE TRIGGER document_version_no_update
BEFORE UPDATE ON document_version
BEGIN
    SELECT RAISE(ABORT, 'refused: document_version is add-only');
END;

CREATE TRIGGER document_link_no_delete
BEFORE DELETE ON document_link
BEGIN
    SELECT RAISE(ABORT, 'refused: document_link is add-only');
END;

CREATE TRIGGER document_link_no_update
BEFORE UPDATE ON document_link
BEGIN
    SELECT RAISE(ABORT, 'refused: document_link is add-only');
END;

CREATE TRIGGER approval_event_no_delete
BEFORE DELETE ON approval_event
BEGIN
    SELECT RAISE(ABORT, 'refused: approval_event is add-only');
END;

CREATE TRIGGER approval_event_no_update
BEFORE UPDATE ON approval_event
BEGIN
    SELECT RAISE(ABORT, 'refused: approval_event is add-only');
END;

CREATE TRIGGER audit_event_no_delete
BEFORE DELETE ON audit_event
BEGIN
    SELECT RAISE(ABORT, 'refused: audit_event is add-only');
END;

CREATE TRIGGER audit_event_no_update
BEFORE UPDATE ON audit_event
BEGIN
    SELECT RAISE(ABORT, 'refused: audit_event is add-only');
END;

CREATE TRIGGER signed_file_no_delete
BEFORE DELETE ON signed_file
BEGIN
    SELECT RAISE(ABORT, 'refused: signed_file is add-only');
END;

CREATE TRIGGER signed_file_no_update
BEFORE UPDATE ON signed_file
BEGIN
    SELECT RAISE(ABORT, 'refused: signed_file is add-only');
END;

CREATE TRIGGER filing_event_no_delete
BEFORE DELETE ON filing_event
BEGIN
    SELECT RAISE(ABORT, 'refused: filing_event is add-only');
END;

CREATE TRIGGER filing_event_no_update
BEFORE UPDATE ON filing_event
BEGIN
    SELECT RAISE(ABORT, 'refused: filing_event is add-only');
END;

CREATE TRIGGER filing_job_no_delete
BEFORE DELETE ON filing_job
BEGIN
    SELECT RAISE(ABORT, 'refused: filing_job rows are kept');
END;

CREATE TRIGGER filing_job_state_only
BEFORE UPDATE ON filing_job
WHEN OLD.id IS NOT NEW.id
    OR OLD.document_id IS NOT NEW.document_id
    OR OLD.kind IS NOT NEW.kind
    OR OLD.target_folder IS NOT NEW.target_folder
    OR OLD.files IS NOT NEW.files
    OR OLD.created_at IS NOT NEW.created_at
BEGIN
    SELECT RAISE(ABORT, 'refused: filing_job allows state and attempts only');
END;

CREATE TRIGGER journal_no_delete
BEFORE DELETE ON journal
BEGIN
    SELECT RAISE(ABORT, 'refused: journal rows are kept');
END;

CREATE TRIGGER journal_status_only
BEFORE UPDATE ON journal
WHEN OLD.status != 'proposed'
    OR NEW.status NOT IN ('approved', 'withdrawn', 'rejected')
    OR OLD.id IS NOT NEW.id
    OR OLD.journal_date IS NOT NEW.journal_date
    OR OLD.narration IS NOT NEW.narration
    OR OLD.source IS NOT NEW.source
    OR OLD.prepared_by IS NOT NEW.prepared_by
    OR OLD.prepared_at IS NOT NEW.prepared_at
    OR OLD.document_version_id IS NOT NEW.document_version_id
    OR OLD.reverses_journal_id IS NOT NEW.reverses_journal_id
    OR OLD.revises_journal_id IS NOT NEW.revises_journal_id
BEGIN
    SELECT RAISE(ABORT, 'refused: journal allows a status transition from proposed only');
END;

CREATE TRIGGER journal_line_no_delete
BEFORE DELETE ON journal_line
BEGIN
    SELECT RAISE(ABORT, 'refused: journal_line is add-only');
END;

CREATE TRIGGER journal_line_no_update
BEFORE UPDATE ON journal_line
BEGIN
    SELECT RAISE(ABORT, 'refused: journal_line is add-only');
END;

-- A journal category is a child of RemixMix whose name starts with the stored prefix.
CREATE TRIGGER journal_line_business_category
BEFORE INSERT ON journal_line
WHEN NOT EXISTS (
    SELECT 1
    FROM categories c
    WHERE c.id = NEW.category_id
      AND c.parent_id = (
          SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'journal_category_parent_id'
      )
      AND c.name LIKE (
          SELECT value || '%' FROM settings WHERE key = 'journal_category_name_prefix'
      )
)
BEGIN
    SELECT RAISE(ABORT, 'refused: journal category must be a RemixMix Business child');
END;

-- Stub. Bank sign: amount_cents when is_credit = 1, otherwise minus amount_cents.
-- Approved journal lines: credit positive, debit negative. Personal-account
-- Director Loan exceptions are applied when reports read this view (C6).
CREATE VIEW ledger_posting AS
SELECT
    'bank' AS source,
    t.id AS source_id,
    date(t.timestamp, 'unixepoch') AS date,
    t.description AS description,
    t.category_id AS category_id,
    CASE WHEN t.is_credit = 1 THEN t.amount_cents ELSE -t.amount_cents END AS amount_pence,
    CAST(NULL AS INTEGER) AS document_id
FROM transactions t
WHERE t.category_id IS NOT NULL
UNION ALL
SELECT
    'journal' AS source,
    jl.id AS source_id,
    j.journal_date AS date,
    j.narration AS description,
    jl.category_id AS category_id,
    CASE WHEN jl.credit_pence > 0 THEN jl.credit_pence ELSE -jl.debit_pence END AS amount_pence,
    (
        SELECT dv.document_id
        FROM document_version dv
        WHERE dv.id = j.document_version_id
    ) AS document_id
FROM journal_line jl
JOIN journal j ON j.id = jl.journal_id
WHERE j.status = 'approved';
