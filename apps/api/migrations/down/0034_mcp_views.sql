DROP VIEW IF EXISTS v_accounts;
DROP VIEW IF EXISTS v_transactions;
DROP VIEW IF EXISTS v_plan_accounts;
DROP VIEW IF EXISTS v_plan_events;
DROP VIEW IF EXISTS v_bills;
DROP VIEW IF EXISTS v_goals;
DROP VIEW IF EXISTS v_holdings;
DROP VIEW IF EXISTS v_categories;
DELETE FROM _sqlx_migrations WHERE version = 34;
