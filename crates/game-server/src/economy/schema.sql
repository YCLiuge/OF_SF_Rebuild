CREATE TABLE IF NOT EXISTS of_native_econ_items (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    instance boolean NOT NULL, item_key bigint NOT NULL CHECK(item_key BETWEEN 1 AND 4294967295),
    payload bytea NOT NULL, PRIMARY KEY(uid,instance,item_key)
);
CREATE TABLE IF NOT EXISTS of_native_econ_mail (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    mail_id bigint NOT NULL CHECK(mail_id BETWEEN 1 AND 4294967295),
    payload bytea NOT NULL, external_settlement boolean NOT NULL DEFAULT false,
    PRIMARY KEY(uid,mail_id)
);
CREATE TABLE IF NOT EXISTS of_native_econ_delivery (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    kind text NOT NULL, PRIMARY KEY(uid,kind)
);
CREATE TABLE IF NOT EXISTS of_native_econ_claims (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    mail_id bigint NOT NULL, claimed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY(uid,mail_id)
);
CREATE TABLE IF NOT EXISTS of_native_econ_collect (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    session text NOT NULL, packet bigint NOT NULL, mail_id bigint NOT NULL,
    reply bytea NOT NULL, PRIMARY KEY(uid,session,packet,mail_id)
);
CREATE TABLE IF NOT EXISTS of_native_econ_starters(version text PRIMARY KEY);
CREATE TABLE IF NOT EXISTS of_native_econ_pass_data(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,series text NOT NULL,key text NOT NULL,value bigint NOT NULL CHECK(value>=0),PRIMARY KEY(uid,series,key)
);
CREATE TABLE IF NOT EXISTS of_native_econ_pass_claims(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,series text NOT NULL,key text NOT NULL,PRIMARY KEY(uid,series,key)
);
CREATE TABLE IF NOT EXISTS of_native_econ_pass_zero_baselines(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,period text NOT NULL,goals bigint[] NOT NULL,PRIMARY KEY(uid,period)
);
CREATE TABLE IF NOT EXISTS of_native_econ_gift_modes(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, gift bigint NOT NULL,
    staged boolean NOT NULL, PRIMARY KEY(uid,gift)
);
CREATE TABLE IF NOT EXISTS of_native_econ_event_days(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,activity bigint NOT NULL,
    last_day bigint NOT NULL,days bigint NOT NULL CHECK(days>0),first_ms bigint NOT NULL,PRIMARY KEY(uid,activity)
);
CREATE TABLE IF NOT EXISTS of_native_econ_staged_claims(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, activity bigint NOT NULL,goal bigint NOT NULL,
    PRIMARY KEY(uid,activity,goal)
);
CREATE TABLE IF NOT EXISTS of_native_econ_starter_items(
    version text NOT NULL REFERENCES of_native_econ_starters, instance boolean NOT NULL,
    item_key bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(version,instance,item_key)
);
CREATE TABLE IF NOT EXISTS of_native_econ_roots(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    version text REFERENCES of_native_econ_starters
);
CREATE TABLE IF NOT EXISTS of_native_econ_removed(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    instance boolean NOT NULL,item_key bigint NOT NULL,PRIMARY KEY(uid,instance,item_key)
);
CREATE OR REPLACE VIEW of_native_econ_inventory AS
    SELECT uid,instance,item_key,payload FROM of_native_econ_items
    UNION ALL
    SELECT r.uid,b.instance,b.item_key,b.payload FROM of_native_econ_roots r
    JOIN of_native_econ_starter_items b USING(version)
    WHERE NOT EXISTS(SELECT 1 FROM of_native_econ_items o WHERE o.uid=r.uid AND o.instance=b.instance AND o.item_key=b.item_key)
    AND NOT EXISTS(SELECT 1 FROM of_native_econ_removed d WHERE d.uid=r.uid AND d.instance=b.instance AND d.item_key=b.item_key);
CREATE TABLE IF NOT EXISTS of_native_econ_achievements(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    achievement bigint NOT NULL,count bigint NOT NULL,PRIMARY KEY(uid,achievement)
);
CREATE TABLE IF NOT EXISTS of_native_econ_characters(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,character_id bigint NOT NULL,
    payload bytea NOT NULL,PRIMARY KEY(uid,character_id)
);
CREATE TABLE IF NOT EXISTS of_native_econ_recruit(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,pool bigint NOT NULL,
    pulls bigint NOT NULL DEFAULT 0,misses integer NOT NULL DEFAULT 0,sr_misses integer NOT NULL DEFAULT 0,
    picked boolean NOT NULL DEFAULT false,PRIMARY KEY(uid,pool)
);
CREATE TABLE IF NOT EXISTS of_native_econ_recruit_log(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,pool bigint NOT NULL,
    seq bigint NOT NULL,item bigint NOT NULL,at bigint NOT NULL,detail bytea NOT NULL,PRIMARY KEY(uid,pool,seq)
);
CREATE INDEX IF NOT EXISTS of_native_econ_recruit_log_by_time ON of_native_econ_recruit_log(uid,at);
CREATE TABLE IF NOT EXISTS of_native_econ_recruit_receipts(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,epoch bigint NOT NULL,
    packet bigint NOT NULL,pool bigint NOT NULL,single boolean NOT NULL,reply bytea NOT NULL,
    PRIMARY KEY(uid,epoch,packet,pool,single)
);
CREATE TABLE IF NOT EXISTS of_native_econ_owned(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,item bigint NOT NULL,PRIMARY KEY(uid,item)
);
CREATE TABLE IF NOT EXISTS of_native_econ_instance_watermark(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,high bigint NOT NULL
);
ALTER TABLE of_native_econ_recruit_log ALTER COLUMN detail DROP NOT NULL;
ALTER TABLE of_native_econ_recruit_log ADD COLUMN IF NOT EXISTS source_record_id bigint;
ALTER TABLE of_native_econ_recruit_log ADD COLUMN IF NOT EXISTS source_origin text;
ALTER TABLE of_native_econ_recruit_log ADD COLUMN IF NOT EXISTS source_is_new boolean;
ALTER TABLE of_native_econ_recruit_log ADD COLUMN IF NOT EXISTS source_extras jsonb;
ALTER TABLE of_native_econ_recruit ADD COLUMN IF NOT EXISTS picked_item bigint;
CREATE UNIQUE INDEX IF NOT EXISTS of_native_econ_recruit_source ON of_native_econ_recruit_log(uid,source_record_id) WHERE source_record_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS of_native_econ_policy (
    single boolean PRIMARY KEY CHECK(single), settings text, permanent boolean NOT NULL
);
CREATE TABLE IF NOT EXISTS of_native_econ_choices(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, banner bigint NOT NULL,selected bigint NOT NULL,PRIMARY KEY(uid,banner)
);
ALTER TABLE of_native_econ_recruit_receipts ADD COLUMN IF NOT EXISTS tutorial boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS of_native_econ_fashion_wishes(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    reward_group bigint NOT NULL,item bigint NOT NULL,misses integer NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS of_native_econ_shop_counts(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, product text NOT NULL,
    bought bigint NOT NULL CHECK(bought BETWEEN 0 AND 4294967295),PRIMARY KEY(uid,product)
);
CREATE TABLE IF NOT EXISTS of_native_econ_shop_receipts(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, session bigint NOT NULL,packet bigint NOT NULL,
    request bytea NOT NULL, reply bytea NOT NULL,PRIMARY KEY(uid,session,packet,request)
);
CREATE TABLE IF NOT EXISTS of_native_econ_event_policy(single boolean PRIMARY KEY CHECK(single),settings text);
CREATE TABLE IF NOT EXISTS of_native_econ_reserved_codes(code text PRIMARY KEY);
CREATE TABLE IF NOT EXISTS of_native_econ_offers(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,product text NOT NULL,mail_id bigint NOT NULL,PRIMARY KEY(uid,product),UNIQUE(uid,mail_id));
CREATE TABLE IF NOT EXISTS of_native_econ_mail_sequence(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,high bigint NOT NULL);
CREATE TABLE IF NOT EXISTS of_native_econ_gift_receipts(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,request text NOT NULL,shop bigint NOT NULL,grid bigint NOT NULL,reply bytea NOT NULL,PRIMARY KEY(uid,request));
CREATE TABLE IF NOT EXISTS of_native_econ_month(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,expires bigint NOT NULL,days bigint NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS of_native_econ_month_days(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,day date NOT NULL,PRIMARY KEY(uid,day));
CREATE TABLE IF NOT EXISTS of_native_econ_koi(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,cents bigint NOT NULL,issued bigint NOT NULL,expires bigint NOT NULL,settled boolean NOT NULL,PRIMARY KEY(uid,event));
CREATE TABLE IF NOT EXISTS of_native_econ_koi_codes(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,seq bigint NOT NULL,code text NOT NULL,PRIMARY KEY(uid,event,seq),UNIQUE(event,code));
CREATE TABLE IF NOT EXISTS of_native_econ_cmd_receipts(uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,session bigint NOT NULL,cmd integer NOT NULL,packet bigint NOT NULL,
    request bytea NOT NULL,reply bytea NOT NULL,PRIMARY KEY(uid,session,cmd,packet,request));
CREATE TABLE IF NOT EXISTS of_native_mutation_receipts (
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
    session bigint NOT NULL,msg integer NOT NULL,packet bigint NOT NULL,digest bytea NOT NULL,
    result bytea NOT NULL,PRIMARY KEY(uid,session,msg,packet,digest)
);
CREATE TABLE IF NOT EXISTS of_native_econ_tool_wear (
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,
    legacy_wear bigint NOT NULL CHECK(legacy_wear>=0)
);
CREATE TABLE IF NOT EXISTS of_native_archaeology_counts(uid bigint REFERENCES of_native_players ON DELETE CASCADE,pool bigint NOT NULL,count bigint NOT NULL,PRIMARY KEY(uid,pool));
CREATE TABLE IF NOT EXISTS of_native_econ_pet_limits(
    uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,capacity bigint NOT NULL
);
ALTER TABLE of_native_players ADD COLUMN IF NOT EXISTS treasure_fields integer NOT NULL DEFAULT 0;
CREATE TABLE IF NOT EXISTS of_native_econ_signs(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,state text NOT NULL);
CREATE TABLE IF NOT EXISTS of_native_regular_counts(uid bigint REFERENCES of_native_players ON DELETE CASCADE,edition text NOT NULL,period text NOT NULL,kind bigint NOT NULL,param bigint NOT NULL,count bigint NOT NULL CHECK(count>=0),PRIMARY KEY(uid,edition,period,kind,param));
CREATE TABLE IF NOT EXISTS of_native_regular_claims(uid bigint REFERENCES of_native_players ON DELETE CASCADE,system text NOT NULL,key text NOT NULL,PRIMARY KEY(uid,system,key));
CREATE TABLE IF NOT EXISTS of_native_regular_wish(uid bigint REFERENCES of_native_players ON DELETE CASCADE,edition text NOT NULL,last_day bigint NOT NULL DEFAULT 0,days bigint NOT NULL DEFAULT 0,txt text NOT NULL DEFAULT '',PRIMARY KEY(uid,edition));
CREATE TABLE IF NOT EXISTS of_native_regular_finished(uid bigint REFERENCES of_native_players ON DELETE CASCADE,quest bigint NOT NULL,PRIMARY KEY(uid,quest));
ALTER TABLE of_native_econ_roots ADD COLUMN IF NOT EXISTS regular_quests_imported boolean NOT NULL DEFAULT false;
CREATE TABLE IF NOT EXISTS of_native_sandbag_days(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,day bigint NOT NULL,hits bigint NOT NULL CHECK(hits>=0),PRIMARY KEY(uid,event,day));
CREATE TABLE IF NOT EXISTS of_native_sandbag_totals(event bigint NOT NULL,stripe smallint NOT NULL CHECK(stripe BETWEEN -1 AND 127),hits bigint NOT NULL CHECK(hits>=0),PRIMARY KEY(event,stripe));
CREATE TABLE IF NOT EXISTS of_native_sandbag_boxes(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,wire bigint NOT NULL,seq bigint NOT NULL,day bigint NOT NULL,slot bigint NOT NULL,pool bigint NOT NULL,item bigint NOT NULL,qty bigint NOT NULL CHECK(qty>0),created bigint NOT NULL,used boolean NOT NULL DEFAULT false,PRIMARY KEY(uid,event,seq));
CREATE INDEX IF NOT EXISTS of_native_sandbag_seq ON of_native_sandbag_boxes(uid,wire,seq);
CREATE TABLE IF NOT EXISTS of_native_sandbag_milestones(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,tier bigint NOT NULL,PRIMARY KEY(uid,event,tier));
CREATE TABLE IF NOT EXISTS of_native_referral_presence(uid bigint PRIMARY KEY REFERENCES of_native_players ON DELETE CASCADE,last_seen bigint NOT NULL,until bigint NOT NULL);
CREATE TABLE IF NOT EXISTS of_native_referral_codes(owner bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,code text NOT NULL UNIQUE,PRIMARY KEY(owner,event));
CREATE TABLE IF NOT EXISTS of_native_referral_links(guest bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,owner bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED,prior_orders bigint NOT NULL,PRIMARY KEY(guest,event),CHECK(guest<>owner));
CREATE INDEX IF NOT EXISTS of_native_referral_guests ON of_native_referral_links(owner,event,guest);
CREATE TABLE IF NOT EXISTS of_native_referral_days(guest bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,day text NOT NULL,PRIMARY KEY(guest,event,day));
CREATE TABLE IF NOT EXISTS of_native_referral_claims(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,goal bigint NOT NULL,PRIMARY KEY(uid,event,goal));
CREATE TABLE IF NOT EXISTS of_native_referral_bound(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,PRIMARY KEY(uid,event));
CREATE TABLE IF NOT EXISTS of_native_econ_wheel_draws(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,seq bigint NOT NULL,slot bigint NOT NULL,item bigint NOT NULL,quantity bigint NOT NULL,at bigint NOT NULL,discounted boolean NOT NULL,PRIMARY KEY(uid,event,seq));
CREATE TABLE IF NOT EXISTS of_native_econ_wheel_tallies(uid bigint REFERENCES of_native_players ON DELETE CASCADE,event bigint NOT NULL,slot bigint NOT NULL,draws bigint NOT NULL CHECK(draws>0),discounted boolean NOT NULL,PRIMARY KEY(uid,event,slot));
CREATE TABLE IF NOT EXISTS of_native_retired_mutations(
    uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE, session bigint NOT NULL,
    PRIMARY KEY(uid,session)
);
CREATE OR REPLACE FUNCTION of_native_retire_mutations() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO of_native_retired_mutations(uid,session)
        SELECT OLD.uid,coalesce(OLD.economic_session,OLD.epoch)
        WHERE EXISTS(SELECT 1 FROM of_native_mutation_receipts
                     WHERE uid=OLD.uid AND session=coalesce(OLD.economic_session,OLD.epoch))
        ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;
CREATE OR REPLACE TRIGGER of_native_mutation_session AFTER UPDATE OF economic_session ON of_native_players
    FOR EACH ROW WHEN (OLD.epoch>0 AND coalesce(OLD.economic_session,OLD.epoch) IS DISTINCT FROM NEW.economic_session)
    EXECUTE FUNCTION of_native_retire_mutations();
CREATE TABLE IF NOT EXISTS of_native_recovery (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    kind text NOT NULL, key text NOT NULL, value text NOT NULL,
    PRIMARY KEY(uid,kind,key)
);
CREATE TABLE IF NOT EXISTS of_native_prayer (
    uid bigint PRIMARY KEY REFERENCES of_native_players(uid) ON DELETE CASCADE,
    day text NOT NULL DEFAULT '', selected bigint[] NOT NULL DEFAULT '{}'
);
CREATE TABLE IF NOT EXISTS of_native_prayer_quests (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    quest bigint NOT NULL,payload bytea NOT NULL,PRIMARY KEY(uid,quest)
);
CREATE TABLE IF NOT EXISTS of_native_prayer_notices (
    uid bigint NOT NULL REFERENCES of_native_players(uid) ON DELETE CASCADE,
    seq bigint GENERATED ALWAYS AS IDENTITY,msg integer NOT NULL,payload bytea NOT NULL,
    PRIMARY KEY(uid,seq)
);
