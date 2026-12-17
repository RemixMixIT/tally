DROP VIEW IF EXISTS v_net_worth_history;
DROP TABLE IF EXISTS net_worth_history;
DELETE FROM _sqlx_migrations WHERE version = 37;
