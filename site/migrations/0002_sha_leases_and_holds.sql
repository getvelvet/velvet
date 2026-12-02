-- Forward migration from 0001_init.sql:
-- 1. Scope held pull request rows to (pr_number, head_sha, github_user_id) so an evaluator on an
--    older head SHA can never overwrite or delete holds belonging to a newer head SHA.
-- 2. Add per-SHA mutual-exclusion lease columns to cla_sha_revisions so check-run publication and
--    hold updates for a head SHA are serialized across concurrent Workers.

CREATE TABLE IF NOT EXISTS cla_pr_checks_v2 (
  pr_number       INTEGER NOT NULL,
  github_user_id  INTEGER NOT NULL,
  github_login    TEXT    NOT NULL DEFAULT '',
  head_sha        TEXT    NOT NULL,
  installation_id INTEGER NOT NULL,
  reason          TEXT    NOT NULL DEFAULT 'unsigned',
  created_at      TEXT    NOT NULL,
  PRIMARY KEY (pr_number, head_sha, github_user_id)
);

INSERT OR IGNORE INTO cla_pr_checks_v2 (
  pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at
)
SELECT
  pr_number, github_user_id, github_login, head_sha, installation_id, reason, created_at
FROM cla_pr_checks;

DROP TABLE cla_pr_checks;
ALTER TABLE cla_pr_checks_v2 RENAME TO cla_pr_checks;
CREATE INDEX IF NOT EXISTS cla_pr_checks_by_user ON cla_pr_checks (github_user_id);

ALTER TABLE cla_sha_revisions ADD COLUMN lease_owner TEXT;
ALTER TABLE cla_sha_revisions ADD COLUMN lease_until INTEGER NOT NULL DEFAULT 0;
