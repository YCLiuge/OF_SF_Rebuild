ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS import_pristine boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS of_native_import_previews(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    id text NOT NULL, plan jsonb NOT NULL, counts jsonb NOT NULL, expires timestamptz NOT NULL);
CREATE INDEX IF NOT EXISTS of_native_import_preview_expiry ON of_native_import_previews(expires);
CREATE TABLE IF NOT EXISTS of_native_personal_receipts(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    id text NOT NULL, counts jsonb NOT NULL, state text NOT NULL, sealed boolean NOT NULL DEFAULT false);
CREATE TABLE IF NOT EXISTS of_native_import_delta(
    uid bigint REFERENCES of_native_players ON DELETE CASCADE, entity text NOT NULL, k jsonb NOT NULL,
    prior jsonb, applied jsonb, PRIMARY KEY(uid,entity,k));
CREATE TABLE IF NOT EXISTS of_native_import_uid_holds(label bigint PRIMARY KEY,uid bigint NOT NULL UNIQUE REFERENCES of_native_players ON DELETE CASCADE);
CREATE TABLE IF NOT EXISTS of_native_import_name_holds(name_key text PRIMARY KEY,uid bigint NOT NULL UNIQUE REFERENCES of_native_players ON DELETE CASCADE);
CREATE TABLE IF NOT EXISTS of_native_import_quest_history(uid bigint REFERENCES of_native_players ON DELETE CASCADE,quest bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(uid,quest));
CREATE OR REPLACE FUNCTION of_native_seal_personal() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE minimum bigint;
BEGIN
    UPDATE of_native_personal_receipts SET sealed=true WHERE uid=NEW.uid AND NOT sealed;
    IF FOUND THEN
        DELETE FROM of_native_import_delta WHERE uid=NEW.uid;
        DELETE FROM of_native_import_uid_holds WHERE uid=NEW.uid;
        DELETE FROM of_native_import_name_holds WHERE uid=NEW.uid;
    END IF;
    SELECT greatest(1,
        nullif(current_setting('ofsf.fishing_min_level',true),'')::bigint,
        (SELECT f.floor FROM of_native_personal_receipts r JOIN of_native_fishing_receipts f
         ON f.uid=r.uid AND f.receipt=r.id WHERE r.uid=NEW.uid AND r.sealed AND r.state='applied')) INTO minimum;
    IF minimum > 1 THEN
        INSERT INTO of_native_life_base(uid,kind,level,proficiency) VALUES(NEW.uid,2,minimum,0)
        ON CONFLICT(uid,kind) DO UPDATE SET level=excluded.level WHERE of_native_life_base.level<excluded.level;
    END IF;
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER of_native_personal_entry AFTER UPDATE OF epoch ON of_native_players
    FOR EACH ROW WHEN (NEW.epoch>OLD.epoch) EXECUTE FUNCTION of_native_seal_personal();

-- Both identifier lists originate from the server. The import document supplies values only.
CREATE OR REPLACE FUNCTION of_native_personal_snapshot(owner bigint,entities text[],fields text[])
RETURNS TABLE(entity text,k jsonb,v jsonb) LANGUAGE plpgsql STABLE AS $$
DECLARE tab text; pk text;
BEGIN
    RETURN QUERY SELECT 'of_native_players'::text,to_jsonb(kv.key),CASE WHEN kv.key='hide_value' THEN to_jsonb((kv.value#>>'{}')::integer & 2) ELSE kv.value END
        FROM of_native_players p CROSS JOIN LATERAL jsonb_each(to_jsonb(p)) kv
        WHERE p.uid=owner AND kv.key=ANY(fields);
    FOREACH tab IN ARRAY entities LOOP
        SELECT string_agg(format('%L,r.%I',a.attname,a.attname),',' ORDER BY a.attnum) INTO STRICT pk
          FROM pg_index i JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=ANY(i.indkey)
          WHERE i.indrelid=tab::regclass AND i.indisprimary;
        IF pk IS NULL THEN RAISE EXCEPTION 'missing import journal primary key for %',tab; END IF;
        RETURN QUERY EXECUTE format('SELECT %L::text,jsonb_build_object(%s),to_jsonb(r) FROM %I r WHERE %I=$1',tab,pk,tab,CASE WHEN tab='of_native_home_furniture' THEN 'player' ELSE 'uid' END) USING owner;
    END LOOP;
END $$;

CREATE OR REPLACE FUNCTION of_native_personal_undo(owner bigint,entities text[],fields text[])
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE tab text; pk text; key_match text; sets text; kv record;
BEGIN
    IF EXISTS(
        WITH current_rows AS MATERIALIZED (
            SELECT * FROM of_native_personal_snapshot(owner,entities,fields)
        ), journal AS MATERIALIZED (
            SELECT entity,k,applied FROM of_native_import_delta WHERE uid=owner
        )
        (SELECT entity,k,applied FROM journal WHERE applied IS NOT NULL
         EXCEPT SELECT entity,k,v FROM current_rows)
        UNION ALL
        (SELECT entity,k,NULL::jsonb FROM journal WHERE applied IS NULL
         INTERSECT SELECT entity,k,NULL::jsonb FROM current_rows)
    ) THEN RETURN false; END IF;
    FOR kv IN SELECT k#>>'{}' AS key,prior FROM of_native_import_delta
        WHERE uid=owner AND entity='of_native_players' LOOP
        IF NOT kv.key=ANY(fields) THEN RETURN false;END IF;
        IF kv.key='hide_value' THEN
            UPDATE of_native_players SET hide_value=(hide_value & ~2) | (kv.prior#>>'{}')::integer WHERE uid=owner;
            CONTINUE;
        END IF;
        EXECUTE format('UPDATE of_native_players SET %1$I=(jsonb_populate_record(NULL::of_native_players,jsonb_build_object(%1$L,$2::jsonb))).%1$I WHERE uid=$1',kv.key)
          USING owner,kv.prior;
    END LOOP;
    FOREACH tab IN ARRAY entities LOOP
        IF NOT EXISTS(SELECT FROM of_native_import_delta d WHERE d.uid=owner AND d.entity=tab) THEN CONTINUE;END IF;
        SELECT string_agg(format('%I',a.attname),',' ORDER BY a.attnum) FILTER(WHERE a.attnum=ANY(i.indkey)),
               string_agg(format('r.%1$I=key.%1$I',a.attname),' AND ' ORDER BY a.attnum) FILTER(WHERE a.attnum=ANY(i.indkey)),
               string_agg(format('%I=EXCLUDED.%I',a.attname,a.attname),',' ORDER BY a.attnum) FILTER(WHERE NOT a.attnum=ANY(i.indkey))
          INTO pk,key_match,sets FROM pg_index i JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum>0 AND NOT a.attisdropped
          WHERE i.indisprimary AND i.indrelid=tab::regclass;
        EXECUTE format('DELETE FROM %1$I r USING of_native_import_delta d CROSS JOIN LATERAL jsonb_populate_record(NULL::%1$I,d.k) key
          WHERE d.uid=$1 AND d.entity=$2 AND d.prior IS NULL AND %2$s',tab,key_match) USING owner,tab;
        EXECUTE format('INSERT INTO %1$I SELECT (jsonb_populate_record(NULL::%1$I,d.prior)).* FROM of_native_import_delta d WHERE d.uid=$1 AND d.entity=$2 AND d.prior IS NOT NULL ON CONFLICT (%2$s) %3$s',tab,pk,
          CASE WHEN sets IS NULL THEN 'DO NOTHING' ELSE 'DO UPDATE SET '||sets END) USING owner,tab;
    END LOOP;
    RETURN true;
END $$;
