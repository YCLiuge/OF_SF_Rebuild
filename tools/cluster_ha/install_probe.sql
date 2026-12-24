-- PostgreSQL 17. Run once as the DBA in the realm DB, through psql -X.
-- :reader is a NEW, NOLOGIN role name. :observer is a pre-provisioned login.
-- Never give either login membership in the reader role.
\set ON_ERROR_STOP on
BEGIN;
CREATE ROLE :"reader" NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;
GRANT pg_read_all_stats TO :"reader";
GRANT EXECUTE ON FUNCTION pg_catalog.pg_control_system() TO :"reader";
CREATE SCHEMA ofsf_ha AUTHORIZATION :"reader";
REVOKE ALL ON SCHEMA ofsf_ha FROM PUBLIC;
SET LOCAL ROLE :"reader";
SET LOCAL search_path TO pg_catalog, pg_temp;

-- An observation must be pinned to an independently approved target. The
-- generation string identifies the physical supervisor. It confers no rights.
CREATE FUNCTION ofsf_ha.observe(
    expected_system text, expected_database text, expected_address inet,
    expected_port integer, expected_timeline bigint,
    expected_writer text, expected_game_address inet,
    expected_peer text, expected_replication_role text, expected_peer_address inet,
    confirmed pg_lsn
) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
AS $$
DECLARE
    generation text;
    n integer;
    peer record;
    now_at timestamptz;
    wal pg_lsn;
BEGIN
    IF expected_system IS DISTINCT FROM (SELECT system_identifier::text FROM pg_control_system())
       OR expected_database IS DISTINCT FROM current_database()::text
       OR expected_address IS NULL OR expected_address IS DISTINCT FROM inet_server_addr()
       OR expected_port IS DISTINCT FROM inet_server_port()
       OR pg_is_in_recovery() THEN
        RETURN '{"blocked":"database"}';
    END IF;
    wal := pg_current_wal_insert_lsn();
    IF expected_timeline IS NULL OR expected_timeline NOT BETWEEN 1 AND 4294967295
       OR lpad(upper(to_hex(expected_timeline)), 8, '0') <> left(pg_walfile_name(wal), 8) THEN
        RETURN '{"blocked":"timeline"}';
    END IF;
    IF expected_peer IS NULL OR expected_peer !~ '^[a-z][a-z0-9_]{0,62}$'
       OR current_setting('synchronous_standby_names') <> 'FIRST 1 (' || expected_peer || ')'
       OR current_setting('fsync') <> 'on' OR current_setting('full_page_writes') <> 'on'
       OR current_setting('synchronous_commit') <> 'on' THEN
        RETURN '{"blocked":"sync_policy"}';
    END IF;

    -- Same DB, same backend, strict key namespace. See realm_lease.rs.
    WITH locks AS MATERIALIZED (
        SELECT pid, mode, objsubid, classid, objid
          FROM pg_locks
         WHERE locktype = 'advisory' AND granted
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
    )
    SELECT count(*), min(encode(sha256(convert_to(concat_ws('/',
               a.pid, extract(epoch FROM a.backend_start), g.classid, g.objid), 'UTF8')), 'hex'))
      INTO n, generation
      FROM pg_stat_activity a
      JOIN locks p ON p.pid = a.pid AND p.mode = 'ShareLock' AND p.objsubid = 1
                  AND p.classid = (6177445104::bigint >> 32)::oid
                  AND p.objid = (6177445104::bigint & 4294967295)::oid
      JOIN locks r ON r.pid = a.pid AND r.mode = 'ExclusiveLock' AND r.objsubid = 1
                  AND r.classid = (6177445105::bigint >> 32)::oid
                  AND r.objid = (6177445105::bigint & 4294967295)::oid
      JOIN locks g ON g.pid = a.pid AND g.mode = 'ExclusiveLock' AND g.objsubid = 2
     WHERE a.datname = current_database() AND a.backend_type = 'client backend'
       AND a.application_name = 'ofsf-realm-control'
       AND a.usename::text = expected_writer AND a.client_addr = expected_game_address;
    IF n <> 1 THEN
        RETURN '{"blocked":"realm_owner"}';
    END IF;

    -- A duplicate application_name is ambiguous even if only one is sync.
    SELECT count(*) OVER () AS peers, usename, client_addr, state, sync_state,
           flush_lsn, replay_lsn, reply_time
      INTO peer
      FROM pg_stat_replication WHERE application_name = expected_peer;
    now_at := clock_timestamp();
    IF NOT FOUND OR peer.peers <> 1 OR peer.usename::text IS DISTINCT FROM expected_replication_role
       OR expected_peer_address IS NULL OR peer.client_addr IS DISTINCT FROM expected_peer_address
       OR peer.state IS DISTINCT FROM 'streaming' OR peer.sync_state IS DISTINCT FROM 'sync'
       OR peer.reply_time IS NULL OR now_at - peer.reply_time NOT BETWEEN interval '0s' AND interval '15s' THEN
        RETURN '{"blocked":"sync_peer"}';
    END IF;
    IF confirmed IS NULL OR confirmed <= '0/0'::pg_lsn
       OR (pg_current_wal_flush_lsn() >= confirmed AND peer.flush_lsn >= confirmed
           AND peer.replay_lsn >= confirmed) IS NOT TRUE THEN
        RETURN '{"blocked":"watermark"}';
    END IF;
    RETURN jsonb_build_object('generation', generation, 'flush', peer.flush_lsn,
                              'replay', peer.replay_lsn, 'confirmed', confirmed);
END
$$;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA ofsf_ha FROM PUBLIC;
GRANT USAGE ON SCHEMA ofsf_ha TO :"observer";
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA ofsf_ha TO :"observer";
COMMIT;
