-- C1. Document and journal role, separate from is_admin.
-- Exactly one user may be approver. John is that user. Everyone else stays unset.
-- The app never writes this column. Admin and settings screens have no role field.
-- A later Cursor job on Speed may set preparer when the Accountant's login is created.

ALTER TABLE users ADD COLUMN role TEXT
    CHECK (role IS NULL OR role IN ('approver', 'preparer'));

CREATE UNIQUE INDEX users_one_approver ON users(role) WHERE role = 'approver';

UPDATE users SET role = 'approver' WHERE lower(username) = 'john';
