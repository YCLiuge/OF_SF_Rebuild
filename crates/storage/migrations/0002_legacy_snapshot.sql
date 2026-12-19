CREATE TABLE ofsf_assets.legacy_snapshot (
    id integer PRIMARY KEY CHECK(id=1),
    identity_hash text NOT NULL,
    game_hash text NOT NULL,
    projection_hash text NOT NULL,
    imported_at timestamptz NOT NULL DEFAULT transaction_timestamp()
);
CREATE TABLE ofsf_assets.legacy_uid (
    uid bigint PRIMARY KEY REFERENCES ofsf_assets.player(uid),
    player_id bigint NOT NULL UNIQUE,
    wire_uid bigint NOT NULL UNIQUE
);
CREATE TABLE ofsf_assets.legacy_stack (
    uid bigint NOT NULL REFERENCES ofsf_assets.legacy_uid,
    item_id bigint NOT NULL,
    source_item bytea NOT NULL,
    PRIMARY KEY(uid,item_id)
);
UPDATE ofsf_assets.version SET revision=2 WHERE revision=1;
