-- psql -X -w -qAt -f probe.sql. Require a zero exit AND the exact READY line.
-- An unpinned observation may be collected with ofsf_ha.observe(...) by the
-- trusted scheduler. Never infer the expected generation from this same check.
\set ON_ERROR_STOP on
BEGIN READ ONLY;
SET LOCAL search_path TO pg_catalog, pg_temp;
SET LOCAL statement_timeout TO '2s';
WITH sample AS MATERIALIZED (
    SELECT ofsf_ha.observe(
        :'system_id', :'realm_db', :'db_ip', :'db_port', :'timeline',
        :'writer', :'game_ip', :'peer', :'replicator', :'peer_ip', :'lsn'
    ) AS observed
)
SELECT coalesce(observed ->> 'generation' = :'generation', false) AS authorized,
       coalesce(observed ->> 'blocked', 'generation') AS reason
  FROM sample
\gset
COMMIT;
\if :authorized
\echo READY
\else
\warn BLOCK :reason
DO $$ BEGIN RAISE EXCEPTION 'realm readiness check failed'; END $$;
\endif
