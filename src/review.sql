-- One case per source message. Keep model runs and moderator actions separate
-- so that neither reclassification nor corrections rewrite the original.
CREATE TABLE IF NOT EXISTS review_cases (
    id INTEGER PRIMARY KEY,
    room TEXT NOT NULL,
    event TEXT NOT NULL UNIQUE,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    image_uri TEXT,
    input TEXT NOT NULL,
    created INTEGER NOT NULL DEFAULT (unixepoch()),
    mod_room TEXT,
    post TEXT UNIQUE,
    ban_reason TEXT,
    unbanned_by TEXT
);

CREATE TABLE IF NOT EXISTS review_policies (
    id INTEGER PRIMARY KEY,
    questions TEXT NOT NULL UNIQUE
);

-- Unselected routine scans retain only metadata for late reports.
CREATE TABLE IF NOT EXISTS review_runs (
    id INTEGER PRIMARY KEY,
    event TEXT NOT NULL,
    source TEXT NOT NULL,
    ts INTEGER NOT NULL DEFAULT (unixepoch()),
    policy INTEGER NOT NULL REFERENCES review_policies(id),
    metadata TEXT NOT NULL,
    failures TEXT
);
CREATE INDEX IF NOT EXISTS runs_by_event ON review_runs(event, source);
CREATE INDEX IF NOT EXISTS runs_by_time ON review_runs(ts);

CREATE TABLE IF NOT EXISTS review_actions (
    id INTEGER PRIMARY KEY,
    case_id INTEGER NOT NULL REFERENCES review_cases(id),
    event TEXT NOT NULL UNIQUE,
    reviewer TEXT NOT NULL,
    action TEXT NOT NULL,
    ts INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX IF NOT EXISTS actions_by_case ON review_actions(case_id);
