-- Reverse of 0028_user_role.sql. Drops the role column and the single-approver index.

DROP INDEX IF EXISTS users_one_approver;
ALTER TABLE users DROP COLUMN role;

DELETE FROM _sqlx_migrations WHERE version = 28;
