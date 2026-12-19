CREATE SCHEMA IF NOT EXISTS ofsf_preferences;
CREATE TABLE IF NOT EXISTS ofsf_preferences.realms (
    realm text PRIMARY KEY, ready boolean NOT NULL DEFAULT false, epoch bigint NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS ofsf_preferences.roles (
    realm text NOT NULL REFERENCES ofsf_preferences.realms(realm),
    slot text NOT NULL,
    PRIMARY KEY (realm, slot)
);
CREATE TABLE IF NOT EXISTS ofsf_preferences.entries (
    realm text NOT NULL, slot text NOT NULL,
    key bytea NOT NULL CHECK (octet_length(key) <= 256),
    value bytea NOT NULL CHECK (octet_length(value) <= 32768),
    PRIMARY KEY (realm, slot, key),
    FOREIGN KEY (realm, slot) REFERENCES ofsf_preferences.roles(realm, slot)
);
CREATE TABLE IF NOT EXISTS ofsf_preferences.retired_slots (
    realm text NOT NULL REFERENCES ofsf_preferences.realms(realm),
    slot text NOT NULL,
    PRIMARY KEY (realm,slot)
);
CREATE TABLE IF NOT EXISTS ofsf_preferences.decor_realms (
    realm text PRIMARY KEY REFERENCES ofsf_preferences.realms(realm), ready boolean NOT NULL DEFAULT false
);
CREATE TABLE IF NOT EXISTS ofsf_preferences.room_decor (
    realm text NOT NULL,slot text NOT NULL,position bigint NOT NULL CHECK(position BETWEEN 1 AND 4294967295),
    payload bytea NOT NULL,PRIMARY KEY(realm,slot,position),
    FOREIGN KEY(realm,slot) REFERENCES ofsf_preferences.roles(realm,slot) ON DELETE CASCADE
);

-- Store one accepted command per round-trip. Only first inserts contend on the
-- slot quota. Epoch replacement is rare and takes the exclusive advisory lock.
CREATE OR REPLACE FUNCTION ofsf_preferences.put(r text, generation bigint, s text, k bytea, v bytea)
RETURNS boolean LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(hashtextextended(r, 3930));
    IF NOT EXISTS (SELECT 1 FROM ofsf_preferences.realms WHERE realm=r AND ready AND epoch=generation) THEN
        RAISE EXCEPTION 'stale realm owner' USING ERRCODE='55000';
    END IF;
    PERFORM pg_advisory_xact_lock_shared(hashtextextended(r || ':' || s, 3933));
    IF EXISTS (SELECT 1 FROM ofsf_preferences.retired_slots WHERE realm=r AND slot=s) THEN
        RETURN false;
    END IF;
    UPDATE ofsf_preferences.entries SET value=v WHERE realm=r AND slot=s AND key=k;
    IF FOUND THEN RETURN true; END IF;
    INSERT INTO ofsf_preferences.roles VALUES(r,s) ON CONFLICT DO NOTHING;
    PERFORM 1 FROM ofsf_preferences.roles WHERE realm=r AND slot=s FOR UPDATE;
    UPDATE ofsf_preferences.entries SET value=v WHERE realm=r AND slot=s AND key=k;
    IF FOUND THEN RETURN true; END IF;
    IF (SELECT count(*) FROM ofsf_preferences.entries WHERE realm=r AND slot=s) >= 1024 THEN
        RETURN false;
    END IF;
    INSERT INTO ofsf_preferences.entries VALUES(r,s,k,v);
    RETURN true;
END;
$$;
