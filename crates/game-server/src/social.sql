ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS name_digest bytea;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS brief bytea;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS sex int NOT NULL DEFAULT 0;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS hide_value int NOT NULL DEFAULT 0;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS hide_birthday boolean NOT NULL DEFAULT false;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS phone_case bigint;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS wallpaper bigint;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS avatar_frame bigint;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS pendant bigint;
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS party bytea;
CREATE OR REPLACE FUNCTION of_native_name_digest() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.name_digest=sha256(convert_to('of-private-name-v1','UTF8') || decode('00','hex') || convert_to(NEW.name_key,'UTF8'));
    RETURN NEW;
END
$$;
CREATE OR REPLACE TRIGGER of_native_name_digest BEFORE INSERT OR UPDATE OF name_key ON of_native_players
FOR EACH ROW EXECUTE FUNCTION of_native_name_digest();
UPDATE of_native_players SET name_key=name_key WHERE name_digest IS NULL;
CREATE INDEX IF NOT EXISTS of_native_names_by_digest ON of_native_players(name_digest);
CREATE TABLE IF NOT EXISTS of_native_friends (
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    other_uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    status int NOT NULL, alias text NOT NULL DEFAULT '', tag bigint NOT NULL DEFAULT 0,
    intimacy bigint NOT NULL DEFAULT 0, background bigint NOT NULL DEFAULT 0,
    PRIMARY KEY(owner,other_uid)
);
CREATE INDEX IF NOT EXISTS of_native_friends_by_status ON of_native_friends(owner,status,other_uid);
CREATE TABLE IF NOT EXISTS of_native_friend_gifts(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    gift_day date NOT NULL,used integer NOT NULL
);
CREATE TABLE IF NOT EXISTS of_native_privacy_receipts (
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    session bigint NOT NULL, seq bigint GENERATED ALWAYS AS IDENTITY, msg int NOT NULL,
    packet bigint NOT NULL, value int NOT NULL, result int NOT NULL,
    PRIMARY KEY(owner,session,msg,packet,value)
);
CREATE INDEX IF NOT EXISTS of_native_privacy_recent ON of_native_privacy_receipts(owner,seq DESC);
