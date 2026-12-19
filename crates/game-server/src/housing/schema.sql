CREATE TABLE IF NOT EXISTS of_native_homes(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    opened boolean NOT NULL DEFAULT true, likes bigint NOT NULL DEFAULT 0, visits bigint NOT NULL DEFAULT 0,
    bonus_points integer NOT NULL DEFAULT 0, bonus_likes integer NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS of_native_home_decor(
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    pos integer NOT NULL, data bytea NOT NULL, PRIMARY KEY(owner,pos)
);
CREATE TABLE IF NOT EXISTS of_native_home_visitors(
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    visitor bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,
    likes bigint NOT NULL DEFAULT 0, PRIMARY KEY(owner,visitor)
);
CREATE TABLE IF NOT EXISTS of_native_home_days(
    visitor bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    day date NOT NULL, used integer NOT NULL
);
CREATE TABLE IF NOT EXISTS of_native_home_receipts(
    player bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, epoch bigint NOT NULL, room bigint NOT NULL,
    msg integer NOT NULL, packet bigint NOT NULL, request bytea NOT NULL,response bytea NOT NULL,
    PRIMARY KEY(player,epoch,room,msg,packet)
);
CREATE TABLE IF NOT EXISTS of_native_home_furniture(
    room bigint NOT NULL, fid bigint NOT NULL, player bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    item bigint NOT NULL, points int NOT NULL CHECK(points>=0), data bytea NOT NULL, PRIMARY KEY(room,fid)
);
CREATE INDEX IF NOT EXISTS of_native_home_furniture_player ON of_native_home_furniture(player,room,item);
CREATE TABLE IF NOT EXISTS of_native_home_hand(
    player bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE, fid bigint NOT NULL UNIQUE, item bigint NOT NULL
);
ALTER TABLE of_native_home_hand ADD COLUMN IF NOT EXISTS room bigint NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS of_native_home_hand_room ON of_native_home_hand(room);
ALTER TABLE of_native_home_visitors ALTER CONSTRAINT of_native_home_visitors_visitor_fkey DEFERRABLE INITIALLY DEFERRED;
CREATE SEQUENCE IF NOT EXISTS of_native_home_fids START WITH 10000000;
CREATE TABLE IF NOT EXISTS of_native_home_schemes(
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,slot int NOT NULL CHECK(slot BETWEEN 0 AND 2),
    name text NOT NULL DEFAULT '',layout bytea,PRIMARY KEY(owner,slot)
);
CREATE TABLE IF NOT EXISTS of_native_home_residents(
    owner bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,character bigint NOT NULL,
    fid bigint NOT NULL,seat int NOT NULL CHECK(seat>=0),data bytea NOT NULL,
    PRIMARY KEY(owner,character),UNIQUE(owner,fid,seat)
);

CREATE TABLE IF NOT EXISTS of_native_arcade_score(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, period text NOT NULL, used bigint NOT NULL CHECK(used>=0),PRIMARY KEY(uid,period));
CREATE TABLE IF NOT EXISTS of_native_gomoku_solo(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,digest bytea NOT NULL,receipt bytea NOT NULL);
