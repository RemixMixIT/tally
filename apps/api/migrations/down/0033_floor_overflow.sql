ALTER TABLE plan_accounts DROP COLUMN overflow_account_id;
DELETE FROM _sqlx_migrations WHERE version = 33;
