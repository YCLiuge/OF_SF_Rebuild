-- One restriction per player, separate lifetimes and permissions for chat and admission.
CREATE SEQUENCE IF NOT EXISTS of_restriction_revision;
ALTER TABLE of_native_bans ADD COLUMN IF NOT EXISTS actor text NOT NULL DEFAULT '';
ALTER TABLE of_native_bans ADD COLUMN IF NOT EXISTS revision bigint NOT NULL DEFAULT nextval('of_restriction_revision');
CREATE UNIQUE INDEX IF NOT EXISTS of_bans_by_revision ON of_native_bans(revision);
CREATE TABLE IF NOT EXISTS of_native_mutes (
    uid bigint PRIMARY KEY REFERENCES of_native_players(uid) ON DELETE CASCADE,
    reason text NOT NULL, actor text NOT NULL,
    created timestamptz NOT NULL DEFAULT now(), expires timestamptz,
    revision bigint NOT NULL UNIQUE DEFAULT nextval('of_restriction_revision')
);
CREATE TABLE IF NOT EXISTS of_native_chat_pace (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    kind int NOT NULL CHECK (kind BETWEEN 0 AND 2),
    sent bigint NOT NULL,
    fingerprint bytea,
    run integer NOT NULL,
    PRIMARY KEY(uid,kind)
);
CREATE TABLE IF NOT EXISTS of_native_incidents (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    category text NOT NULL, packet bigint NOT NULL,
    peak bigint NOT NULL CHECK(peak > 0), window_ms int NOT NULL CHECK(window_ms > 0),
    occurrences bigint NOT NULL, first_at timestamptz NOT NULL, last_at timestamptz NOT NULL,
    kicked boolean NOT NULL, state text NOT NULL DEFAULT 'open' CHECK(state IN ('open','resolved','dismissed')),
    reviewer text NOT NULL DEFAULT '', note text NOT NULL DEFAULT '', reviewed_at timestamptz,
    revision bigint NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX IF NOT EXISTS of_open_incidents ON of_native_incidents(uid,category) WHERE state='open';
-- A second sample of an old open incident should bring it back to the
-- top of the inbox without changing the persistent ID used by reviewers.
CREATE SEQUENCE IF NOT EXISTS of_incident_feed_revision;
ALTER TABLE of_native_incidents ADD COLUMN IF NOT EXISTS feed_id bigint NOT NULL DEFAULT nextval('of_incident_feed_revision');
CREATE UNIQUE INDEX IF NOT EXISTS of_incident_feed_all ON of_native_incidents(feed_id DESC);
CREATE INDEX IF NOT EXISTS of_incident_feed_state ON of_native_incidents(state,feed_id DESC);
CREATE INDEX IF NOT EXISTS of_incident_retention ON of_native_incidents(reviewed_at) WHERE reviewed_at IS NOT NULL;
CREATE TABLE IF NOT EXISTS of_native_safety (
    singleton boolean PRIMARY KEY CHECK(singleton),
    revision bigint NOT NULL DEFAULT 0, settings jsonb NOT NULL
);
