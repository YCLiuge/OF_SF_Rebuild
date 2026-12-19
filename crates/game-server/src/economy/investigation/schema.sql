CREATE TABLE IF NOT EXISTS of_native_explorations(uid bigint REFERENCES of_native_players ON DELETE CASCADE,activity bool NOT NULL,area bigint NOT NULL,completed bigint NOT NULL,started bigint NOT NULL,quick bool NOT NULL,claimed bool NOT NULL,finds bigint[] NOT NULL,PRIMARY KEY(uid,activity,area));
CREATE TABLE IF NOT EXISTS of_native_interval_offers(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,kind bigint NOT NULL,expires bigint NOT NULL,area bigint NOT NULL);
CREATE TABLE IF NOT EXISTS of_native_interval_runs(owner bigint REFERENCES of_native_players ON DELETE CASCADE,created bigint NOT NULL,kind bigint NOT NULL,finish bigint NOT NULL,area bigint NOT NULL,claimed bool NOT NULL,PRIMARY KEY(owner,created));
CREATE UNIQUE INDEX IF NOT EXISTS of_native_interval_active ON of_native_interval_runs(owner) WHERE NOT claimed;
CREATE TABLE IF NOT EXISTS of_native_interval_members(owner bigint,created bigint,uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,joined bigint NOT NULL,claimed bool NOT NULL,PRIMARY KEY(owner,created,uid),FOREIGN KEY(owner,created) REFERENCES of_native_interval_runs ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED);
CREATE INDEX IF NOT EXISTS of_native_interval_outstanding ON of_native_interval_members(uid,created DESC) WHERE NOT claimed;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS interval_offered bool NOT NULL DEFAULT false;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS supply_next bigint;
