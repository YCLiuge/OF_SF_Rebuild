//! Called by management::code_tests::native_reward_codes on its disposable
//! loopback-only database, after the normal runtime and migrations are ready.
use super::super::{change, directory, list, Fault};
use crate::{economy, management::registry, proto as pb, proto::item_info::Item};
use prost::Message;
use serde_json::{json, Value};
use sqlx::PgPool;

#[test]
fn code_editor_contract() {
    let fields = |name| &registry::get(name).unwrap().input["properties"];
    for name in ["mail.send", "codes.issue"] {
        assert!(fields(name)["rewards"].get("maxItems").is_none());
    }
    assert_eq!(fields("accounts.items.mutate")["items"]["maxItems"], 16);
    assert_eq!(fields("rewards.catalog")["bulk"]["type"], "boolean");
    assert_eq!(fields("codes.issue")["revision"]["type"], "string");
    assert_eq!(
        fields("codes.issue")["update_settings"]["enum"],
        json!([true])
    );
    assert_eq!(fields("codes.issue")["enabled"]["type"], "boolean");
    assert_eq!(super::quota(&json!(0)).unwrap(), 0);
    assert!(super::quota(&json!(10_000_001)).is_err());
    assert!(super::expiry(&json!("2031-02-29 11:22:33")).is_err());
}

async fn get(db: &PgPool, key: &str) -> Value {
    let page = list(db, &json!({"query":key,"limit":10,"include_names":true}))
        .await
        .unwrap();
    page["codes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == key)
        .unwrap()
        .clone()
}

async fn write(db: &PgPool, data: &Value) -> Result<Value, Fault> {
    change(db, "edit-fixture", "codes.issue", data).await
}

fn settings(row: &Value) -> Value {
    json!({"code":row["code"],"update_settings":true,"revision":row["revision"],
        "quota":row["quota"],"per_player_limit":row["per_player_limit"],"expires_at":row["expires_at"]})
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

async fn claim(db: &PgPool, uid: i64, key: &str, packet: u32) -> anyhow::Result<i32> {
    let wire = pb::UseRedemptionCodeReq { code: key.into() }.encode_to_vec();
    let frames = economy::handle_session(db, uid, "0", 2151, packet, &wire, "")
        .await?
        .unwrap();
    let (_, _, payload) = frames.last().unwrap();
    Ok(pb::UseRedemptionCodeRsp::decode(payload.as_slice())?.status)
}

async fn gold(db: &PgPool, uid: i64) -> anyhow::Result<i64> {
    let wire: Vec<u8> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_inventory
        WHERE uid=$1 AND NOT instance AND item_key=101",
    )
    .bind(uid)
    .fetch_one(db)
    .await?;
    let detail = pb::ItemDetail::decode(wire.as_slice())?;
    let Some(Item::BaseItem(item)) = detail.main_item.unwrap().item else {
        panic!("gold")
    };
    Ok(item.num)
}

pub(in crate::management) async fn regression(db: &PgPool) -> anyhow::Result<()> {
    const KEY: &str = "EDIT-LIVE";
    let first = player(db, "edit-a").await?;
    let second = player(db, "edit-b").await?;
    let issued =
        json!({"code":KEY,"quota":0,"per_player_limit":4,"rewards":[{"item":101,"quantity":7}]});
    write(db, &issued).await.unwrap();
    let initial = get(db, KEY).await;
    let mut edit = settings(&initial);
    for (field, value) in [
        ("kind", json!("inherit")),
        ("used", json!(88)),
        ("update_limit", json!(true)),
        ("update_settings", json!(false)),
        ("enabled", json!("true")),
        ("quota", json!(-1)),
        ("per_player_limit", json!(0)),
        ("rewards", json!([])),
        ("rewards", Value::Null),
        ("expires_at", json!("2031-02-29 00:00:00")),
        ("revision", json!("stale")),
    ] {
        let mut invalid = edit.clone();
        invalid[field] = value;
        assert_eq!(write(db, &invalid).await.unwrap_err().0, 400, "{field}");
    }
    let mut special = edit.clone();
    special["code"] = json!("OFWEAPONS");
    special["rewards"] = issued["rewards"].clone();
    assert_eq!(
        write(db, &special).await.unwrap_err().1,
        "code_not_editable"
    );
    assert_eq!(
        write(db, &issued).await.unwrap_err().1,
        "code_already_issued"
    );
    assert_eq!(claim(db, first, KEY, 1).await?, 1);
    assert_eq!(claim(db, first, KEY, 2).await?, 1);
    assert_eq!(gold(db, first).await?, 14);
    let claimed = get(db, KEY).await;
    assert_eq!(claimed["used"], 2);
    assert_eq!(claimed["revision"], initial["revision"]);
    edit["quota"] = json!(1);
    assert_eq!(
        write(db, &edit).await.unwrap_err().1,
        "code_quota_below_used"
    );
    edit["quota"] = json!(3);
    edit["enabled"] = json!(false);
    edit["rewards"] = json!([{"item":101,"quantity":11}]);
    edit["per_player_limit"] = json!(2);
    assert_eq!(write(db, &edit).await.unwrap()["enabled"], false);
    assert_eq!(
        write(db, &edit).await.unwrap_err().1,
        "code_settings_changed"
    );
    assert_eq!(claim(db, first, KEY, 3).await?, 890);
    assert_eq!(claim(db, first, KEY, 1).await?, 1);
    assert_eq!(gold(db, first).await?, 14);
    let disabled = get(db, KEY).await;
    assert_eq!(disabled["used"], 2);
    assert_eq!(disabled["status"], "disabled");
    let mut enable = settings(&disabled);
    enable["enabled"] = json!(true);
    enable["expires_at"] = json!("2000-01-01 00:00:00");
    write(db, &enable).await.unwrap();
    let expired = get(db, KEY).await;
    assert_eq!(expired["status"], "expired");
    let mut active = settings(&expired);
    active["expires_at"] = Value::Null;
    write(db, &active).await.unwrap();
    assert_eq!(claim(db, first, KEY, 4).await?, 891);
    let mut increase = settings(&get(db, KEY).await);
    increase["per_player_limit"] = json!(4);
    write(db, &increase).await.unwrap();
    assert_eq!(claim(db, first, KEY, 5).await?, 1);
    assert_eq!(gold(db, first).await?, 25);
    assert_eq!(claim(db, second, KEY, 6).await?, 892);
    let exhausted = get(db, KEY).await;
    assert_eq!(exhausted["status"], "exhausted");
    let mut unlimited = settings(&exhausted);
    unlimited["quota"] = json!(0);
    write(db, &unlimited).await.unwrap();
    assert_eq!(claim(db, second, KEY, 7).await?, 1);
    assert_eq!(gold(db, second).await?, 11);
    let current = get(db, KEY).await;
    assert_eq!(current["used"], 4);
    let mut left = settings(&current);
    let mut right = left.clone();
    left["quota"] = json!(4);
    right["quota"] = json!(5);
    let (a, b) = tokio::join!(write(db, &left), write(db, &right));
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(a.err().or(b.err()).unwrap().1, "code_settings_changed");
    assert_eq!(get(db, KEY).await["used"], 4);
    let kept: i64 =
        sqlx::query_scalar("SELECT claim_count FROM of_native_code_claim WHERE uid=$1 AND code=$2")
            .bind(first)
            .bind(KEY)
            .fetch_one(db)
            .await?;
    assert_eq!(kept, 3);
    concurrency(db, first, second).await?;
    bulk_pages(db).await?;
    Ok(())
}

// Force an editor to wait for a shared claim, then force two claims to
// wait for an editor that changes the lock branch.
async fn concurrency(db: &PgPool, first: i64, second: i64) -> anyhow::Result<()> {
    const KEY: &str = "EDIT-RACE";
    let seed =
        json!({"code":KEY,"quota":0,"per_player_limit":8,"rewards":[{"item":101,"quantity":1}]});
    write(db, &seed).await.unwrap();
    let mut cap = settings(&get(db, KEY).await);
    cap["quota"] = json!(1);
    let mut pending = db.begin().await?;
    sqlx::query("SELECT code FROM of_native_codes WHERE code=$1 FOR KEY SHARE")
        .bind(KEY)
        .fetch_one(&mut *pending)
        .await?;
    sqlx::query("INSERT INTO of_native_code_claim(uid,code,claim_count) VALUES($1,$2,2)")
        .bind(first)
        .bind(KEY)
        .execute(&mut *pending)
        .await?;
    let edit = write(db, &cap);
    tokio::pin!(edit);
    tokio::select! {
        result=&mut edit=>panic!("editor failed to wait for pending claim {result:?}"),
        _=tokio::time::sleep(std::time::Duration::from_millis(75))=>{}
    }
    pending.commit().await?;
    assert_eq!(edit.await.unwrap_err().1, "code_quota_below_used");
    let mut edit = db.begin().await?;
    sqlx::query("SELECT code FROM of_native_codes WHERE code=$1 FOR UPDATE")
        .bind(KEY)
        .fetch_one(&mut *edit)
        .await?;
    sqlx::query("UPDATE of_native_codes SET quota=3,used=2 WHERE code=$1")
        .bind(KEY)
        .execute(&mut *edit)
        .await?;
    let a = claim(db, first, KEY, 101);
    let b = claim(db, second, KEY, 102);
    let release = async move {
        tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        edit.commit().await
    };
    let (a, b, committed) = tokio::join!(a, b, release);
    committed?;
    let mut outcomes = [a?, b?];
    outcomes.sort();
    assert_eq!(outcomes, [1, 892]);
    assert_eq!(get(db, KEY).await["used"], 3);
    Ok(())
}

async fn bulk_pages(db: &PgPool) -> anyhow::Result<()> {
    let full = directory::rewards(&json!({"channel":"codes","bulk":true})).unwrap();
    let rewards: Vec<_> = full["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!({"item":item["id"], "quantity":1}))
        .collect();
    assert!(rewards.len() > 10000);
    for suffix in ["A", "B"] {
        let body = json!({"code":format!("EDIT-BATCH-{suffix}"),"quota":1,"rewards":rewards});
        write(db, &body).await.unwrap();
    }
    let mut filter = json!({"query":"EDIT-BATCH-","include_names":true,"limit":40});
    let page = list(db, &filter).await.unwrap();
    assert_eq!(page["total"], 2);
    assert_eq!(page["codes"].as_array().unwrap().len(), 1);
    assert_eq!(page["codes"][0]["reward_count"], rewards.len());
    assert_eq!(
        page["codes"][0]["rewards"].as_object().unwrap().len(),
        rewards.len()
    );
    assert_eq!(page["item_maximums"]["101"], 1_000_000);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next"], "EDIT-BATCH-A");
    filter["after"] = page["next"].clone();
    let next = list(db, &filter).await.unwrap();
    assert_eq!(next["codes"][0]["code"], "EDIT-BATCH-B");
    assert_eq!(next["codes"][0]["reward_count"], rewards.len());
    assert_eq!(next["total"], 2);
    assert_eq!(next["has_more"], false);
    assert!(next["next"].is_null());
    Ok(())
}
