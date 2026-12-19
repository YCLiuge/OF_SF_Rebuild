CREATE SCHEMA IF NOT EXISTS ofsf_assets;

CREATE TABLE ofsf_assets.version (revision integer PRIMARY KEY);
CREATE TABLE ofsf_assets.player (
    uid bigint PRIMARY KEY CHECK (uid BETWEEN 1 AND 4294967294),
    epoch bigint NOT NULL DEFAULT 1 CHECK (epoch > 0)
);
CREATE TABLE ofsf_assets.stack (
    uid bigint NOT NULL REFERENCES ofsf_assets.player,
    item_id bigint NOT NULL CHECK (item_id BETWEEN 1 AND 4294967295),
    quantity bigint NOT NULL CHECK (quantity >= 0),
    PRIMARY KEY (uid, item_id)
);
CREATE TABLE ofsf_assets.operation (
    uid bigint NOT NULL REFERENCES ofsf_assets.player,
    operation_key text NOT NULL,
    owner_epoch bigint NOT NULL,
    item_ids bigint[] NOT NULL,
    deltas bigint[] NOT NULL,
    balances bigint[] NOT NULL,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    PRIMARY KEY (uid, operation_key)
);
CREATE TABLE ofsf_assets.campaign (
    name text PRIMARY KEY,
    item_ids bigint[] NOT NULL,
    quantities bigint[] NOT NULL
);

-- All stack mutations take the same per-player row lock, including claims.
-- An epoch transfer waits for earlier commits and fences all subsequent stale writes.
CREATE FUNCTION ofsf_assets.apply_stack(
    target bigint, wanted_epoch bigint, op_key text, ids bigint[], changes bigint[]
) RETURNS TABLE (quantities bigint[], replayed boolean)
LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    owned_epoch bigint;
    prior ofsf_assets.operation%ROWTYPE;
    totals bigint[];
BEGIN
    SELECT p.epoch INTO owned_epoch FROM ofsf_assets.player AS p
        WHERE p.uid = target FOR NO KEY UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION USING ERRCODE='OF001', MESSAGE='unknown player';
    END IF;
    IF wanted_epoch IS DISTINCT FROM owned_epoch THEN
        RAISE EXCEPTION USING ERRCODE='OF002', MESSAGE='owner epoch changed';
    END IF;
    SELECT * INTO prior FROM ofsf_assets.operation AS o
        WHERE o.uid=target AND o.operation_key=op_key;
    IF FOUND THEN
        IF prior.item_ids IS DISTINCT FROM ids OR prior.deltas IS DISTINCT FROM changes THEN
            RAISE EXCEPTION USING ERRCODE='OF003', MESSAGE='operation key reused with different content';
        END IF;
        RETURN QUERY SELECT prior.balances, true;
        RETURN;
    END IF;

    SELECT array_agg(coalesce(s.quantity, 0::bigint) + input.delta ORDER BY input.ordinal)
        INTO totals
        FROM unnest(ids, changes) WITH ORDINALITY AS input(id, delta, ordinal)
        LEFT JOIN ofsf_assets.stack AS s ON s.uid=target AND s.item_id=input.id;
    IF 0 > ANY(totals) THEN
        RAISE EXCEPTION USING ERRCODE='OF004', MESSAGE='insufficient stack balance';
    END IF;
    INSERT INTO ofsf_assets.stack(uid, item_id, quantity)
        SELECT target, input.id, input.balance FROM unnest(ids, totals) AS input(id, balance)
        ON CONFLICT (uid, item_id) DO UPDATE SET quantity=EXCLUDED.quantity;
    INSERT INTO ofsf_assets.operation(uid,operation_key,owner_epoch,item_ids,deltas,balances)
        VALUES(target,op_key,owned_epoch,ids,changes,totals);
    RETURN QUERY SELECT totals, false;
END
$$;
INSERT INTO ofsf_assets.version VALUES (1);
