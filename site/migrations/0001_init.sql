-- getvelvet.tv D1 schema.
-- No contributor email is ever stored. Network addresses are stored only as salted one-way hashes.

-- One row per person per agreement version. GitHub's numeric user ID is the identity;
-- the login is kept for display and can go stale after a rename.
CREATE TABLE IF NOT EXISTS cla_signatures (
  github_user_id  INTEGER NOT NULL,
  github_login    TEXT    NOT NULL,
  cla_version_sha TEXT    NOT NULL,
  signed_at       TEXT    NOT NULL,
  pr_number       INTEGER,
  ip_hash         TEXT,
  PRIMARY KEY (github_user_id, cla_version_sha)
);

-- Open pull requests whose "Velvet CLA" check is held. One row per blocking person, so a new
-- signature finds every pull request waiting on that user and re-checks it at once.
-- github_user_id = 0 marks a hold that no single signature clears (an author GitHub cannot
-- map to an account, or a pull request with only bot or AI authors).
CREATE TABLE IF NOT EXISTS cla_pr_checks (
  pr_number       INTEGER NOT NULL,
  github_user_id  INTEGER NOT NULL,
  github_login    TEXT    NOT NULL DEFAULT '',
  head_sha        TEXT    NOT NULL,
  installation_id INTEGER NOT NULL,
  reason          TEXT    NOT NULL DEFAULT 'unsigned',
  created_at      TEXT    NOT NULL,
  PRIMARY KEY (pr_number, github_user_id)
);

CREATE INDEX IF NOT EXISTS cla_pr_checks_by_user ON cla_pr_checks (github_user_id);

-- Coordinates PR comment creation across concurrent webhook/sign runs so at most one
-- CLA status comment is ever created per pull request.
CREATE TABLE IF NOT EXISTS cla_pr_comments (
  pr_number  INTEGER PRIMARY KEY,
  comment_id INTEGER,
  body_hash  TEXT,
  claimed_at TEXT    NOT NULL
);

-- Monotonic per-commit revision counter fencing concurrent check-run writes so a slow or
-- stale webhook never overwrites a newer evaluation (sibling open/close or signature).
CREATE TABLE IF NOT EXISTS cla_sha_revisions (
  head_sha TEXT    PRIMARY KEY,
  rev      INTEGER NOT NULL
);

-- Interest in future tracks. voter_hash is a salted one-way hash of the network address,
-- used only to count each visitor once per track. email is optional and never returned by any route.
CREATE TABLE IF NOT EXISTS demand_votes (
  feature_key TEXT NOT NULL,
  voter_hash  TEXT NOT NULL,
  email       TEXT,
  created_at  TEXT NOT NULL,
  PRIMARY KEY (feature_key, voter_hash)
);
