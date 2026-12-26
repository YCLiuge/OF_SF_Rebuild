//! Manager issuance through the real game entitlement path, on an empty local test realm.
use super::codes;
use crate::{economy, proto as pb, proto::item_info::Item, wire::MAX_BODY};
use prost::Message;
use serde_json::{json, Value};
use sqlx::{postgres::PgConnectOptions, PgPool};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

const NORMAL: u32 = 2151;
const INHERIT: u32 = 3001;
const WEAPONS: &str = "OFWEAPONS";

// Simulate the old primary key and two-column claim table before normal
// startup. An existing claim must still count even without a previous counter.
async fn legacy_schema(db: &PgPool) -> anyhow::Result<i64> {
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(db)
        .await?;
    let uid = player(db, "legacy").await?;
    sqlx::raw_sql(
        r#"
        CREATE TABLE of_native_codes(
            code text PRIMARY KEY,kind text NOT NULL CHECK(kind IN ('redemption','inherit')),
            quota bigint NOT NULL CHECK(quota>=0),expires_at text,rewards text NOT NULL,
            enabled boolean NOT NULL DEFAULT true,used bigint NOT NULL DEFAULT 0
        );
        CREATE TABLE of_native_code_claim(
            uid bigint NOT NULL REFERENCES of_native_players ON DELETE CASCADE,
            code text NOT NULL REFERENCES of_native_codes,PRIMARY KEY(uid,code)
        );
        INSERT INTO of_native_codes(code,kind,quota,rewards,used) VALUES
            ('LEGACY','redemption',0,'{"101":7}',0),
            ('IMPORTED','inherit',0,'{"101":7}',19);
    "#,
    )
    .execute(db)
    .await?;
    sqlx::query("INSERT INTO of_native_code_claim VALUES($1,'LEGACY')")
        .bind(uid)
        .execute(db)
        .await?;
    Ok(uid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Needs empty local isolated_reward_codes, OFSF_CODE_TEST_PORT / PASSWORD and OFSF_RESOURCES"]
async fn native_reward_codes() -> anyhow::Result<()> {
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(std::env::var("OFSF_CODE_TEST_PORT")?.parse()?)
        .database("isolated_reward_codes")
        .username("weapon_regression")
        .password(&std::env::var("OFSF_CODE_TEST_PASSWORD")?);
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(16)
        .connect_with(options)
        .await?;
    let empty: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM pg_tables WHERE schemaname='public')")
            .fetch_one(&db)
            .await?;
    anyhow::ensure!(empty, "requires a fresh test database");
    let legacy = legacy_schema(&db).await?;
    let resources = PathBuf::from(std::env::var("OFSF_RESOURCES")?);
    let _runtime = crate::runtime::Runtime::open(db.clone(), &resources).await?;
    sqlx::raw_sql(include_str!("campaigns.sql"))
        .execute(&db)
        .await?;
    let old = row(&db, "LEGACY").await;
    assert_eq!(old["used"], 1);
    assert_eq!(old["per_player_limit"], 1);
    assert_eq!(count(&db, legacy, "LEGACY").await?, 1);
    redeem(&db, legacy, NORMAL, 1, "LEGACY", 891).await?;
    assert_eq!(row(&db, "IMPORTED").await["used"], 19);
    redeem(&db, legacy, INHERIT, 3, "IMPORTED", 1).await?;
    assert_eq!(row(&db, "IMPORTED").await["used"], 20);
    sqlx::query("INSERT INTO of_native_codes(code,kind,quota,rewards) VALUES('OLD-BROKEN','redemption',0,'invalid')")
        .execute(&db).await?;
    assert!(row(&db, "OLD-BROKEN").await["description"]
        .as_str()
        .is_some());
    redeem(&db, legacy, NORMAL, 4, "OLD-BROKEN", 890).await?;
    assert_eq!(count(&db, legacy, "OLD-BROKEN").await?, 0);
    issue(
        &db,
        json!({"code":"LEGACY","update_limit":true,"per_player_limit":2}),
    )
    .await;
    redeem(&db, legacy, NORMAL, 2, "LEGACY", 1).await?;
    assert_eq!(count(&db, legacy, "LEGACY").await?, 2);
    assert_eq!(row(&db, "LEGACY").await["used"], 2);
    eprintln!("Legacy issuance and claim preserved across two migrations");
    limits(
        &db,
        player(&db, "first").await?,
        player(&db, "second").await?,
    )
    .await?;
    eprintln!("Ordinary and inherited limits, replay, edits, expiry and withdrawal passed");
    tokio::time::timeout(std::time::Duration::from_secs(30), concurrent(&db)).await??;
    eprintln!("Simultaneous retries, personal counters, global quota and reconnect passed");
    failure_and_weapons(&db).await?;
    codes::settings_regression(&db).await?;
    super::mail::bulk_regression(&db).await?;
    bulk_code(&db).await?;
    Ok(())
}

async fn bulk_code(db: &PgPool) -> anyhow::Result<()> {
    let uid = player(db, "bulk-code").await?;
    let all = super::directory::rewards(&json!({"channel":"codes", "bulk":true}))
        .ok()
        .unwrap();
    let rewards: Vec<_> = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| json!({"item":r["id"],"quantity":1}))
        .collect();
    assert_eq!(rewards.len(), 11015);
    let code = "BULK-CODE";
    let body = json!({"code":code, "rewards":rewards, "quota":0});
    let mut duplicate = body.clone();
    duplicate["rewards"]
        .as_array_mut()
        .unwrap()
        .push(body["rewards"][0].clone());
    rejected(db, duplicate).await;
    issue(db, body).await;
    let result = redeem(db, uid, NORMAL, 180, code, 1).await?;
    assert_eq!(count(db, uid, code).await?, 1);
    assert!(result.rewards.len() > 10_000);
    assert!(result.notices.len() < 512);
    let replay = redeem(db, uid, NORMAL, 180, code, 1).await?;
    assert_eq!(result.receipt, replay.receipt);
    assert!(replay.notices.is_empty());
    redeem(db, uid, NORMAL, 181, code, 891).await?;
    assert_eq!(count(db, uid, code).await?, 1);
    eprintln!(
        "Bulk code passes: {} entries, {} awards, {} bytes, {} notices",
        rewards.len(),
        result.rewards.len(),
        result.receipt.len(),
        result.notices.len()
    );
    Ok(())
}

fn form(code: &str, quota: i64) -> Value {
    json!({"code":code, "quota":quota, "rewards":[{"item":101,"quantity":7}]})
}

async fn issue(db: &PgPool, body: Value) {
    codes::change(db, "fixture", "codes.issue", &body)
        .await
        .unwrap();
}

async fn rejected(db: &PgPool, body: Value) {
    let err = codes::change(db, "fixture", "codes.issue", &body)
        .await
        .unwrap_err();
    assert!((400..500).contains(&err.0), "{err:?}");
}

async fn row(db: &PgPool, key: &str) -> Value {
    let list = codes::list(db, &json!({"query":key,"limit":40}))
        .await
        .unwrap();
    let field = if key == WEAPONS {
        "builtin_codes"
    } else {
        "codes"
    };
    list[field]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["code"] == key)
        .unwrap()
        .clone()
}

async fn count(db: &PgPool, uid: i64, key: &str) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT coalesce((SELECT claim_count FROM of_native_code_claim WHERE uid=$1 AND code=$2),0)")
        .bind(uid).bind(key).fetch_one(db).await
}

async fn gold(db: &PgPool, uid: i64) -> anyhow::Result<i64> {
    let data: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=101",
    ).bind(uid).fetch_optional(db).await?;
    let Some(data) = data else { return Ok(0) };
    let detail = pb::ItemDetail::decode(data.as_slice())?;
    let Some(Item::BaseItem(item)) = detail.main_item.unwrap().item else {
        panic!("invalid gold")
    };
    Ok(item.num)
}

struct Reply {
    status: i32,
    receipt: Vec<u8>,
    rewards: Vec<pb::ItemDetail>,
    notices: Vec<Vec<pb::ItemDetail>>,
}

async fn request(
    db: &PgPool,
    uid: i64,
    epoch: &str,
    msg: u32,
    packet: u32,
    key: &str,
) -> anyhow::Result<Reply> {
    let body = match msg {
        NORMAL => pb::UseRedemptionCodeReq { code: key.into() }.encode_to_vec(),
        INHERIT => pb::InheritCodeUseReq { code: key.into() }.encode_to_vec(),
        _ => unreachable!(),
    };
    let mut out = economy::handle_session(db, uid, epoch, msg, packet, &body, "")
        .await?
        .unwrap();
    let (id, seq, receipt) = out.pop().unwrap();
    assert_eq!((id, seq), (msg + 1, packet));
    assert!(receipt.len() <= MAX_BODY);
    let (status, rewards) = if msg == NORMAL {
        let reply = pb::UseRedemptionCodeRsp::decode(receipt.as_slice())?;
        (reply.status, reply.rewards)
    } else {
        let reply = pb::InheritCodeUseRsp::decode(receipt.as_slice())?;
        (reply.status, reply.rewards)
    };
    let mut notices = vec![];
    for (kind, seq, bytes) in out {
        if kind == 1520 {
            assert_eq!(seq, 0);
            assert_eq!(
                pb::PlayerLevelExpNotice::decode(bytes.as_slice())?.status,
                1
            );
            continue;
        }
        assert_eq!((kind, seq), (1400, 0));
        assert!(bytes.len() <= MAX_BODY);
        let notice = pb::PackNotice::decode(bytes.as_slice())?;
        assert_eq!(notice.status, 1);
        notices.push(notice.items);
    }
    if status != 1 {
        assert!(rewards.is_empty() && notices.is_empty());
    }
    Ok(Reply {
        status,
        receipt,
        rewards,
        notices,
    })
}

async fn redeem(
    db: &PgPool,
    uid: i64,
    msg: u32,
    packet: u32,
    key: &str,
    status: i32,
) -> anyhow::Result<Reply> {
    let result = request(db, uid, "0", msg, packet, key).await?;
    assert_eq!(result.status, status, "{key} packet {packet}");
    Ok(result)
}

async fn player(db: &PgPool, name: &str) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
                      VALUES($1,$1,$1,$1,'a','b') RETURNING uid",
    )
    .bind(name)
    .fetch_one(db)
    .await
}

async fn race(
    db: &PgPool,
    key: &'static str,
    users: &[i64],
    same_packet: bool,
    denied: i32,
) -> anyhow::Result<usize> {
    let gate = Arc::new(tokio::sync::Barrier::new(users.len()));
    let mut jobs = tokio::task::JoinSet::new();
    for (index, &uid) in users.iter().enumerate() {
        let db = db.clone();
        let gate = gate.clone();
        let packet = if same_packet { 37 } else { 100 + index as u32 };
        jobs.spawn(async move {
            gate.wait().await;
            request(&db, uid, "0", NORMAL, packet, key).await
        });
    }
    let mut grants = 0;
    while let Some(result) = jobs.join_next().await {
        let reply = result??;
        if same_packet {
            assert_eq!(reply.status, 1);
        } else if reply.status != 1 {
            assert_eq!(reply.status, denied);
            continue;
        } else {
            assert_eq!(reply.notices.len(), 1);
        }
        assert_eq!(reply.rewards.len(), 1);
        grants += reply.notices.len();
    }
    Ok(grants)
}

async fn concurrent(db: &PgPool) -> anyhow::Result<()> {
    let mut users = vec![];
    for n in 0..12 {
        users.push(player(db, &format!("racer{n}")).await?);
    }
    let uid = users[0];
    let mut unlimited = form("SHARED", 0);
    unlimited["per_player_limit"] = json!(4);
    issue(db, unlimited).await;
    assert_eq!(race(db, "SHARED", &[uid; 12], true, 0).await?, 1);
    assert_eq!(count(db, uid, "SHARED").await?, 1);
    assert_eq!(race(db, "SHARED", &[uid; 12], false, 891).await?, 3);
    assert_eq!(count(db, uid, "SHARED").await?, 4);
    assert_eq!(gold(db, uid).await?, 28);
    assert_eq!(race(db, "SHARED", &users[1..], false, 891).await?, 11);
    assert_eq!(row(db, "SHARED").await["used"], 15);
    let stored: i64 = sqlx::query_scalar("SELECT used FROM of_native_codes WHERE code='SHARED'")
        .fetch_one(db)
        .await?;
    assert_eq!(stored, 0);

    // A new physical connection can resume the same economic session.
    sqlx::query("UPDATE of_native_players SET epoch=1,economic_session=0 WHERE uid=$1")
        .bind(uid)
        .execute(db)
        .await?;
    let replay = request(db, uid, "1", NORMAL, 37, "SHARED").await?;
    assert!(replay.status == 1 && replay.notices.is_empty());
    assert_eq!(
        request(db, uid, "1", NORMAL, 201, "SHARED").await?.status,
        891
    );
    assert_eq!(gold(db, uid).await?, 28);

    let mut limited = form("LIMITED", 4);
    limited["per_player_limit"] = json!(2);
    issue(db, limited).await;
    assert_eq!(race(db, "LIMITED", &users[1..], false, 892).await?, 4);
    let mut total = 0;
    for &id in &users[1..] {
        let n = count(db, id, "LIMITED").await?;
        total += n;
        assert_eq!(gold(db, id).await?, 7 * (1 + n));
    }
    assert_eq!(total, 4);
    assert_eq!(row(db, "LIMITED").await["used"], 4);
    Ok(())
}

async fn failure_and_weapons(db: &PgPool) -> anyhow::Result<()> {
    let uid = player(db, "failure").await?;
    let mut tx = db.begin().await?;
    economy::enroll_starter(&mut tx, uid).await?;
    tx.commit().await?;
    let mut mixed = form("MIXED", 1);
    mixed["rewards"]
        .as_array_mut()
        .unwrap()
        .push(json!({"item":1101101,"quantity":1}));
    issue(db, mixed).await;
    rejected(db, form("ofweapons", 0)).await;
    rejected(
        db,
        json!({"code":WEAPONS,"update_limit":true,"per_player_limit":2}),
    )
    .await;
    assert!(
        codes::change(db, "fixture", "codes.withdraw", &json!({"code":WEAPONS}))
            .await
            .is_err()
    );
    let used = row(db, WEAPONS).await["used"].as_i64().unwrap();
    let before = economy::inventory(db, uid).await?;
    let balance = gold(db, uid).await?;
    sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,4294967295)")
        .bind(uid)
        .execute(db)
        .await?;
    // The currency item is processed first. Failure to allocate the following
    // weapon must release the quota, the player claim and all inventory writes.
    redeem(db, uid, NORMAL, 21, "MIXED", 1350).await?;
    assert_eq!(count(db, uid, "MIXED").await?, 0);
    assert_eq!(row(db, "MIXED").await["used"], 0);
    redeem(db, uid, INHERIT, 22, WEAPONS, 890).await?;
    redeem(db, uid, NORMAL, 22, WEAPONS, 1350).await?;
    assert_eq!(row(db, WEAPONS).await["used"], used);
    assert_eq!(economy::inventory(db, uid).await?, before);
    let outstanding: i64 =
        sqlx::query_scalar("SELECT count(*) FROM of_native_econ_cmd_receipts WHERE uid=$1")
            .bind(uid)
            .fetch_one(db)
            .await?;
    assert_eq!(outstanding, 0);
    sqlx::query("DELETE FROM of_native_econ_instance_watermark WHERE uid=$1")
        .bind(uid)
        .execute(db)
        .await?;

    // An error writing the final replay receipt must roll back even an
    // otherwise successful reward, both counters, and the generated weapon.
    sqlx::query(
        "ALTER TABLE of_native_econ_cmd_receipts ADD CONSTRAINT fail_receipt CHECK(packet<>21)",
    )
    .execute(db)
    .await?;
    let failed = request(db, uid, "0", NORMAL, 21, "MIXED").await;
    sqlx::query("ALTER TABLE of_native_econ_cmd_receipts DROP CONSTRAINT fail_receipt")
        .execute(db)
        .await?;
    let error = failed.err().expect("receipt write should fail");
    let cause = error
        .downcast_ref::<sqlx::Error>()
        .unwrap()
        .as_database_error()
        .unwrap();
    assert_eq!(cause.constraint(), Some("fail_receipt"));
    assert_eq!(count(db, uid, "MIXED").await?, 0);
    assert_eq!(row(db, "MIXED").await["used"], 0);
    assert_eq!(economy::inventory(db, uid).await?, before);
    redeem(db, uid, NORMAL, 21, "MIXED", 1).await?;
    assert_eq!(gold(db, uid).await?, balance + 7);
    assert_eq!(count(db, uid, "MIXED").await?, 1);
    let prior = economy::inventory(db, uid).await?;

    let (left, right) = tokio::try_join!(
        request(db, uid, "0", NORMAL, 22, WEAPONS),
        request(db, uid, "0", NORMAL, 23, WEAPONS),
    )?;
    let (packet, success, denied) = if left.status == 1 {
        (22, left, right)
    } else {
        (23, right, left)
    };
    assert_eq!((success.status, denied.status), (1, 891));
    let ids = economy::weapon_set::ids();
    assert_eq!(success.rewards.len(), 444);
    assert_eq!(
        success.notices.iter().map(Vec::len).collect::<Vec<_>>(),
        [256, 188]
    );
    assert!(success.notices.iter().flatten().eq(&success.rewards));
    let mut instances = BTreeSet::new();
    for (detail, &id) in success.rewards.iter().zip(ids) {
        let info = detail.main_item.as_ref().unwrap();
        let Some(Item::Weapon(w)) = &info.item else {
            panic!("unexpected non-weapon")
        };
        assert_eq!((info.item_tag, info.item_id, w.weapon_id), (2, id, id));
        assert!(w.instance_id > 0 && instances.insert(w.instance_id));
    }
    let replay = redeem(db, uid, NORMAL, packet, WEAPONS, 1).await?;
    assert_eq!(success.receipt, replay.receipt);
    assert!(replay.notices.is_empty());
    redeem(db, uid, NORMAL, 24, "ofweapons", 891).await?;
    let saved = economy::inventory(db, uid).await?;
    assert_eq!(saved.len(), prior.len() + ids.len());
    assert!(prior
        .iter()
        .chain(&success.rewards)
        .all(|d| saved.contains(d)));
    let permanent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM of_native_permanent_codes WHERE uid=$1 AND code=$2",
    )
    .bind(uid)
    .bind(WEAPONS)
    .fetch_one(db)
    .await?;
    assert_eq!(permanent, 1);
    assert_eq!(count(db, uid, WEAPONS).await?, 0);
    assert_eq!(row(db, WEAPONS).await["used"], used + 1);
    eprintln!(
        "OFWEAPONS persisted 444 instances, 2152 receipt {} bytes",
        success.receipt.len()
    );
    Ok(())
}

async fn limits(db: &PgPool, a: i64, b: i64) -> anyhow::Result<()> {
    for bad in [
        json!(0),
        json!(-1),
        json!(10_000_001),
        json!("2"),
        json!(true),
        json!(1.25),
        Value::Null,
    ] {
        let mut v = form("BAD", 0);
        v["per_player_limit"] = bad;
        rejected(db, v).await;
    }
    let mut max = form("MAXIMUM", 0);
    max["per_player_limit"] = json!(10_000_000);
    issue(db, max).await;
    assert_eq!(row(db, "MAXIMUM").await["per_player_limit"], 10_000_000);
    // The replay key uses the original encoded request. Reject padding beyond
    // the receipt limit, and verify the last accepted length is still cached.
    let padded = player(db, "padded").await?;
    redeem(db, padded, NORMAL, 0, "MAXIMUM", 890).await?;
    let at_limit = format!("{:>128}", "MAXIMUM");
    let over_limit = format!(" {at_limit}");
    redeem(db, padded, NORMAL, 50, &over_limit, 890).await?;
    assert_eq!(count(db, padded, "MAXIMUM").await?, 0);
    let accepted = redeem(db, padded, NORMAL, 50, &at_limit, 1).await?;
    let repeat = redeem(db, padded, NORMAL, 50, &at_limit, 1).await?;
    assert!(repeat.notices.is_empty() && repeat.receipt == accepted.receipt);
    assert_eq!(count(db, padded, "MAXIMUM").await?, 1);
    assert_eq!(gold(db, padded).await?, 7);
    let key = "QUOTAS";
    let start = gold(db, a).await?;
    issue(db, form(key, 4)).await;
    let active = row(db, key).await;
    assert_eq!(active["per_player_limit"], 1);
    assert_eq!(active["status"], "active");
    rejected(db, form(key, 9)).await;
    redeem(db, a, INHERIT, 1, key, 890).await?;
    let initial = redeem(db, a, NORMAL, 1, "quotas", 1).await?;
    assert_eq!((initial.rewards.len(), initial.notices.len()), (1, 1));
    let replay = redeem(db, a, NORMAL, 1, "quotas", 1).await?;
    assert_eq!(initial.receipt, replay.receipt);
    assert!(replay.notices.is_empty());
    redeem(db, a, NORMAL, 2, key, 891).await?;
    assert_eq!(gold(db, a).await?, start + 7);

    // Raising and lowering a live limit must never replace the gift or clear past claims.
    let update = |n| json!({"code":key,"update_limit":true,"per_player_limit":n});
    for (blocked, value) in [
        ("quota", json!(8)),
        ("rewards", json!([{"item":101,"quantity":19}])),
        ("kind", json!("inherit")),
        ("expires_at", json!("2099-12-31 23:59:59")),
    ] {
        let mut edit = update(4);
        edit[blocked] = value;
        rejected(db, edit).await;
    }
    rejected(db, update(0)).await;
    rejected(db, update(10_000_001)).await;
    issue(db, update(2)).await;
    // An unsuccessful packet has no success receipt and may now be retried.
    redeem(db, a, NORMAL, 2, key, 1).await?;
    issue(db, update(1)).await;
    redeem(db, a, NORMAL, 3, key, 891).await?;
    assert_eq!(count(db, a, key).await?, 2);
    issue(db, update(3)).await;
    redeem(db, a, NORMAL, 3, key, 1).await?;
    redeem(db, a, NORMAL, 4, key, 891).await?;
    redeem(db, b, NORMAL, 5, key, 1).await?;
    redeem(db, b, NORMAL, 6, key, 892).await?;
    assert_eq!((count(db, a, key).await?, count(db, b, key).await?), (3, 1));
    assert_eq!(gold(db, a).await?, start + 21);
    let state = row(db, key).await;
    assert_eq!(state["per_player_limit"], 3);
    assert_eq!(state["quota"], 4);
    assert_eq!(state["used"], 4);
    assert_eq!(state["status"], "exhausted");
    assert_eq!(state["kind"], "redemption");
    assert_eq!(state["rewards"], json!({"101":7}));
    assert!(state["expires_at"].is_null());

    let mut expired = form("EXPIRED", 0);
    expired["expires_at"] = json!("2000-01-01 00:00:00");
    issue(db, expired).await;
    redeem(db, a, NORMAL, 7, "EXPIRED", 890).await?;
    assert_eq!(count(db, a, "EXPIRED").await?, 0);
    assert_eq!(row(db, "EXPIRED").await["status"], "expired");
    let mut inherit = form("INHERIT", 0);
    inherit["kind"] = json!("inherit");
    inherit["per_player_limit"] = json!(2);
    issue(db, inherit).await;
    let bad = redeem(db, a, INHERIT, 8, &format!("{:>129}", "INHERIT"), 890).await?;
    assert!(pb::InheritCodeUseRsp::decode(bad.receipt.as_slice())?
        .code_str
        .is_empty());
    assert_eq!(count(db, a, "INHERIT").await?, 0);
    redeem(db, a, NORMAL, 8, "INHERIT", 890).await?;
    redeem(db, a, INHERIT, 0, "INHERIT", 890).await?;
    let first = redeem(db, a, INHERIT, 8, "INHERIT", 1).await?;
    let repeat = redeem(db, a, INHERIT, 8, "INHERIT", 1).await?;
    assert!(repeat.notices.is_empty() && first.receipt == repeat.receipt);
    redeem(db, a, INHERIT, 9, "INHERIT", 1).await?;
    redeem(db, a, INHERIT, 10, "INHERIT", 891).await?;
    assert_eq!(count(db, a, "INHERIT").await?, 2);
    assert_eq!(row(db, "INHERIT").await["used"], 2);
    codes::change(db, "fixture", "codes.withdraw", &json!({"code":"INHERIT"}))
        .await
        .unwrap();
    rejected(
        db,
        json!({"code":"INHERIT","update_limit":true,"per_player_limit":3}),
    )
    .await;
    redeem(db, b, INHERIT, 11, "INHERIT", 890).await?;
    assert_eq!(count(db, b, "INHERIT").await?, 0);
    let withdrawn = row(db, "INHERIT").await;
    assert_eq!(withdrawn["enabled"], false);
    assert_eq!(withdrawn["status"], "disabled");
    assert_eq!(withdrawn["per_player_limit"], 2);
    assert_eq!(withdrawn["used"], 2);
    assert_eq!(gold(db, a).await?, start + 35);
    Ok(())
}
