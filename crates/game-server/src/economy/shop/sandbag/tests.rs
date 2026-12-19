use super::actions::transaction;
use super::*;

pub(in crate::economy) async fn native_sandbag(
    pool: &PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut tx = pool.begin().await?;
    let stamp: i64 = sqlx::query_scalar("SELECT floor(extract(epoch FROM now()))::bigint")
        .fetch_one(&mut *tx)
        .await?;
    let cfg = staged::policy(&mut tx).await?;
    let r = rules()?;
    let open = r
        .rows
        .iter()
        .find_map(|row| r.open(row.id, stamp, &cfg, false))
        .unwrap();
    let header = serde_json::json!({"sandbag_totals":[[open.key,999990]]});
    import_totals(&mut tx, &header).await?;
    import_totals(&mut tx, &header).await?;
    let mut users = vec![];
    for i in 0..16 {
        let name = format!("sand{i}");
        let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,main_snapshot) VALUES($1,$1,$1,$1,'a','b',decode('','hex')) RETURNING uid").bind(name).fetch_one(&mut *tx).await?;
        let old = if i == 0 {
            serde_json::json!({"sandbag_days":[[open.key,1,3]],"sandbag_boxes":[[open.key,1,1,1,5040701,101,80,1,true],[open.key,2,1,1,5040701,101,40,1,false]],"sandbag_claims":[format!("{}:1",open.key)]})
        } else {
            Value::Null
        };
        let mut seed = serde_json::json!({"mails":[],"items":[],"instances":[]});
        if let Some(fields) = old.as_object() {
            for (k, v) in fields {
                seed[k] = v.clone();
            }
        }
        crate::economy::seed_role(&mut tx, uid, &seed).await?;
        users.push(uid);
    }
    tx.commit().await?;
    let req = |hits| {
        pb::ActivitySandbagHitReq {
            activity_id: open.id,
            npc_id: 10301,
            hit_count: hits,
        }
        .encode_to_vec()
    };
    let claim = |kind, seq| {
        pb::ActivitySandbagRewardReq {
            activity_id: open.id,
            reward_type: kind,
            seq_list: seq,
        }
        .encode_to_vec()
    };
    let no = transaction(pool, users[0], 0, 4503, 1, &req(1), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagHitRsp::decode(no[0].2.as_slice())?.status,
        3
    );
    let no = transaction(pool, users[0], 0, 4501, 2, &claim(1, vec![2]), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagRewardRsp::decode(no[0].2.as_slice())?.status,
        2
    );
    let mut jobs = tokio::task::JoinSet::new();
    for uid in &users {
        let uid = *uid;
        let pool = pool.clone();
        let req = req(1);
        jobs.spawn(async move { transaction(&pool, uid, 0, 4503, 3, &req, true).await });
    }
    while let Some(f) = jobs.join_next().await {
        let (f, _, bump) = f??;
        assert!(bump);
        assert_eq!(
            f.iter().map(|p| p.0).collect::<Vec<_>>(),
            [4508, 4500, 4504]
        );
    }
    let logged = super::super::offer_login(pool, users[0], 0, "", "").await?;
    let meter = pb::ActivitySandbagNotice::decode(
        logged.iter().find(|p| p.0 == 4500).unwrap().2.as_slice(),
    )?;
    let me = &meter.info[0];
    assert_eq!(me.server_progress, 1000006);
    assert_eq!(me.server_reward, [1]);
    assert_eq!(
        me.box_list.iter().map(|b| b.seq).collect::<Vec<_>>(),
        [2, 3]
    );
    let replay = transaction(pool, users[0], 0, 4503, 3, &req(1), true).await?;
    assert_eq!(replay.0.len(), 1);
    assert!(!replay.2);
    let reward = transaction(pool, users[0], 0, 4501, 4, &claim(1, vec![2]), false)
        .await?
        .0;
    assert_eq!(
        reward.iter().map(|p| p.0).collect::<Vec<_>>(),
        [1400, 4500, 4502]
    );
    let again = transaction(pool, users[0], 0, 4501, 5, &claim(1, vec![2]), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagRewardRsp::decode(again[0].2.as_slice())?.status,
        207
    );
    let duplicate = transaction(pool, users[0], 0, 4501, 6, &claim(0, vec![2, 2]), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagRewardRsp::decode(duplicate[0].2.as_slice())?.status,
        3
    );
    let bad = transaction(pool, users[0], 0, 4501, 6, &claim(0, vec![2, 1]), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagRewardRsp::decode(bad[0].2.as_slice())?.status,
        207
    );
    let earned = transaction(pool, users[0], 0, 4501, 6, &claim(0, vec![2]), false)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagRewardRsp::decode(earned.last().unwrap().2.as_slice())?.status,
        OK
    );
    let all = transaction(pool, users[1], 0, 4503, 7, &req(100), true)
        .await?
        .0;
    assert_eq!(
        pb::ActivitySandbagDropNotice::decode(all[0].2.as_slice())?
            .box_list
            .len(),
        99
    );
    let capped = transaction(pool, users[1], 0, 4503, 8, &req(100), true)
        .await?
        .0;
    assert_eq!(capped.iter().map(|v| v.0).collect::<Vec<_>>(), [4500, 4504]);
    Ok(())
}
