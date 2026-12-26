//! Executed from the existing isolated native_reward_codes PostgreSQL fixture.
use super::*;
use crate::{economy, wire::MAX_BODY};
use std::collections::BTreeSet;

fn all_items() -> Vec<Value> {
    let mut rewards = Vec::new();
    loop {
        let page = directory::rewards(&json!({"channel":"mail","offset":rewards.len()}))
            .ok()
            .unwrap();
        let rows = page["items"].as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            let id = row["id"].as_u64().unwrap() as u32;
            assert!(!economy::poster_compat::blocked(id), "hidden poster {id}");
            rewards.push(json!({"item":id,"quantity":1}));
        }
        if rewards.len() == page["total"].as_u64().unwrap() as usize {
            break;
        }
    }
    assert!(rewards.len() >= 11_300);
    rewards
}

async fn claim(
    db: &PgPool,
    uid: i64,
    packet: u32,
    mail_id: u32,
) -> anyhow::Result<(pb::OperateMailsRsp, usize, usize)> {
    let request = pb::OperateMailsReq {
        mail_id,
        operate_type: if mail_id == 0 { 4 } else { 5 },
    };
    let frames = economy::handle_session(db, uid, "0", 1125, packet, &request.encode_to_vec(), "")
        .await?
        .unwrap();
    assert_eq!((frames[0].0, frames[0].1), (1126, packet));
    let rsp = pb::OperateMailsRsp::decode(frames[0].2.as_slice())?;
    let mut changes = 0;
    let mut pages = 0;
    assert!(frames.len() < 128 && frames.iter().all(|f| f.2.len() <= MAX_BODY));
    assert!(frames.iter().map(|f| f.2.len()).sum::<usize>() < 3 * 1024 * 1024);
    for (kind, seq, body) in frames.iter().skip(1) {
        assert_eq!(*seq, 0);
        match kind {
            1400 => {
                let pack = pb::PackNotice::decode(body.as_slice())?;
                assert_eq!(pack.status, 1);
                assert!((1..=256).contains(&pack.items.len()));
                changes += pack.items.len();
                pages += 1;
            }
            1520 => assert_eq!(pb::PlayerLevelExpNotice::decode(body.as_slice())?.status, 1),
            _ => panic!("unexpected mail frame {kind}"),
        }
    }
    Ok((rsp, changes, pages))
}

pub(in crate::management) async fn bulk_regression(db: &PgPool) -> anyhow::Result<()> {
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('mailbulk','mailbulk','mailbulk','mailbulk','a','b') RETURNING uid",
    )
    .fetch_one(db)
    .await?;
    let mut body = json!({
        "scope":"account","username":"mailbulk","request_id":"11111111-1111-4111-8111-111111111111",
        "title":"大".repeat(100),"body":"🎁".repeat(2000),"rewards":all_items()
    });
    let expected = attachments(&body)?;
    let (a, b) = tokio::join!(publish(db, "fixture", &body), publish(db, "fixture", &body));
    let first = a.ok().unwrap();
    assert_eq!(first, b.ok().unwrap());
    assert_eq!(first["reward_count"], expected.len());
    let due = first["id"].as_i64().unwrap();
    let (a, b) = tokio::join!(
        deliver(db, uid, 0, due, MailPoll::Heartbeat),
        deliver(db, uid, 0, due, MailPoll::Heartbeat)
    );
    let mut notices = a?.1;
    notices.extend(b?.1);
    assert_eq!(first["mail_count"], notices.len());
    assert!((40..128).contains(&notices.len()));
    assert!(notices.windows(2).all(|p| p[0].mail_id + 1 == p[1].mail_id));
    let issued = first["issued"].as_i64().unwrap();
    for mail in &notices {
        assert_eq!((mail.send_time, mail.overdue_day), (issued, 30));
        assert!(mail.title.chars().count() <= 100);
        assert!(mail.items.len() <= 256);
        let pets = mail
            .items
            .iter()
            .filter(|i| economy::item_tag(i.item_id).unwrap() == Some(56))
            .count();
        assert!(pets == 0 || (pets == mail.items.len() && pets <= 20));
    }
    assert_eq!(
        notices.iter().flat_map(|m| &m.items).collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    let frame = economy::handle_session(db, uid, "0", 1121, 73, &[], "")
        .await?
        .unwrap();
    assert_eq!(frame.len(), 1);
    assert!(frame[0].2.len() <= MAX_BODY);
    assert_eq!(
        pb::GetMailsRsp::decode(frame[0].2.as_slice())?.mails,
        notices
    );
    let start = std::time::Instant::now();
    let (rsp, changed, pages) = claim(db, uid, 74, 0).await?;
    assert_eq!(rsp.status, 1);
    assert_eq!(
        (rsp.mails.len(), rsp.claim_result.len(), changed),
        (notices.len(), expected.len(), expected.len())
    );
    let ids: BTreeSet<_> = expected.iter().map(|i| i.item_id).collect();
    let details = |d: &[pb::ItemDetail]| {
        d.iter()
            .map(|i| i.main_item.as_ref().unwrap().item_id)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(details(&rsp.claim_result), ids);
    let inventory = economy::inventory(db, uid).await?;
    assert_eq!(details(&inventory), ids);
    assert_eq!(inventory.len(), expected.len());
    eprintln!(
        "Mail: {} rewards, {} letters, {} bytes inbox, {} bytes receipt, {} pack pages in {:?}",
        expected.len(),
        notices.len(),
        frame[0].2.len(),
        rsp.encoded_len(),
        pages,
        start.elapsed()
    );
    assert_eq!(claim(db, uid, 75, notices[0].mail_id).await?.0.status, 421);

    body["title"] = json!("second");
    assert!(matches!(
        publish(db, "fixture", &body).await,
        Err(Fault(409, "batch_conflict"))
    ));
    body["request_id"] = json!("22222222-2222-4222-8222-222222222222");
    let second = publish(db, "fixture", &body).await.ok().unwrap();
    let history = list(db, &json!({"limit":100,"include_names":true}))
        .await
        .ok()
        .unwrap();
    assert_eq!(history["batches"].as_array().unwrap().len(), 1);
    assert_eq!(history["batches"][0], second);
    assert_eq!(history["next"], second["id"]);
    let earlier = list(db, &json!({"before":history["next"]}))
        .await
        .ok()
        .unwrap();
    assert_eq!(earlier["batches"][0], first);
    let due = second["id"].as_i64().unwrap();
    assert!(deliver(db, uid, 0, due, MailPoll::Inbox)
        .await?
        .1
        .is_empty());
    let replay = claim(db, uid, 74, 0).await?;
    assert_eq!(replay.0, rsp);
    assert_eq!(replay.1, 0);
    // 72 pets were admitted on the first claim. Insufficient warehouse space
    // must leave whole pet letters pending without blocking all other mail.
    let mixed = claim(db, uid, 76, 0).await?.0;
    assert_eq!(mixed.status, 1);
    assert!(mixed.mails.len() < notices.len() && mixed.claim_result.len() >= expected.len() - 72);
    assert_eq!(claim(db, uid, 77, 0).await?.0.status, 1812);
    sqlx::query(
        "INSERT INTO of_native_econ_pet_limits(uid,capacity) VALUES($1,200)
         ON CONFLICT(uid) DO UPDATE SET capacity=200",
    )
    .bind(uid)
    .execute(db)
    .await?;
    let tail = claim(db, uid, 78, 0).await?.0;
    assert_eq!(tail.status, 1);
    assert_eq!(
        mixed.claim_result.len() + tail.claim_result.len(),
        expected.len()
    );
    assert_eq!(mixed.mails.len() + tail.mails.len(), notices.len());
    assert!(claim(db, uid, 79, 0).await?.0.mails.is_empty());

    starter_inventory(db, body.clone(), expected.len()).await?;

    body["request_id"] = json!("33333333-3333-4333-8333-333333333333");
    body["rewards"] = json!([{"item":10,"quantity":1},{"item":101,"quantity":u32::MAX}]);
    let batch = publish(db, "fixture", &body).await.ok().unwrap();
    let due = batch["id"].as_i64().unwrap();
    let sent = deliver(db, uid, 0, due, MailPoll::Login).await?.1;
    let before = economy::inventory(db, uid).await?;
    let failed = claim(db, uid, 80, sent[0].mail_id).await?;
    assert_eq!((failed.0.status, failed.1), (1350, 0));
    assert!(failed.0.claim_result.is_empty() && failed.0.mails.is_empty());
    assert_eq!(economy::inventory(db, uid).await?, before);
    eprintln!("Mail: concurrent issue and delivery, full history, claim replay, pet capacity and stack overflow passed");
    Ok(())
}

async fn starter_inventory(db: &PgPool, mut body: Value, total: usize) -> anyhow::Result<()> {
    use pb::item_info::Item;
    use std::collections::BTreeMap;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('mailstarter','mailstarter','mailstarter','mailstarter','a','b') RETURNING uid",
    )
    .fetch_one(db)
    .await?;
    let mut tx = db.begin().await?;
    economy::enroll_starter(&mut tx, uid).await?;
    tx.commit().await?;
    assert_eq!(claim(db, uid, 2, 1).await?.0.status, 1);
    let key = |item: &pb::ItemDetail| match item.main_item.as_ref()?.item.as_ref()? {
        Item::Outfit(o) => Some((false, o.outfit_id)),
        Item::Weapon(w) => Some((true, w.instance_id)),
        _ => None,
    };
    let before = economy::inventory(db, uid).await?;
    let owned: BTreeMap<_, _> = before.iter().filter_map(|i| Some((key(i)?, i))).collect();
    assert!(owned.len() > 1000);
    body["request_id"] = json!("44444444-4444-4444-8444-444444444444");
    body["username"] = json!("mailstarter");
    let batch = publish(db, "fixture", &body).await.ok().unwrap();
    let due = batch["id"].as_i64().unwrap();
    // Exhaust the sequence before any letter can be committed. Retrying the
    // unchanged campaign after restoring the allocator must deliver it once.
    sqlx::query(
        "INSERT INTO of_native_econ_mail_sequence VALUES($1,$2)
        ON CONFLICT(uid) DO UPDATE SET high=EXCLUDED.high",
    )
    .bind(uid)
    .bind(i64::from(u32::MAX) - 1)
    .execute(db)
    .await?;
    assert!(deliver(db, uid, 0, due, MailPoll::Login).await.is_err());
    let old: (i64, i64) = sqlx::query_as(
        "SELECT count(*),coalesce((SELECT last_batch FROM of_native_mail_cursor WHERE uid=$1),0)
         FROM of_native_econ_mail WHERE uid=$1",
    )
    .bind(uid)
    .fetch_one(db)
    .await?;
    assert_eq!(old, (1, 0));
    let delete = pb::OperateMailsReq {
        operate_type: 3,
        mail_id: 0,
    };
    let deleted = economy::handle_session(db, uid, "0", 1125, 8, &delete.encode_to_vec(), "")
        .await?
        .unwrap();
    assert_eq!(
        pb::OperateMailsRsp::decode(deleted[0].2.as_slice())?.deleted_mail_ids,
        [1]
    );
    // Restore the pre-campaign absence of a sequence. Claim #1 still exists.
    sqlx::query("DELETE FROM of_native_econ_mail_sequence WHERE uid=$1")
        .bind(uid)
        .execute(db)
        .await?;
    let sent = deliver(db, uid, 0, due, MailPoll::Login).await?.1;
    assert_eq!(sent[0].mail_id, 2);
    assert_eq!(sent.len(), batch["mail_count"]);
    let (receipt, changed, _) = claim(db, uid, 3, 0).await?;
    assert_eq!(receipt.status, 1);
    assert_eq!(receipt.claim_result.len(), total);
    let outfits = owned.keys().filter(|(instance, _)| !instance).count();
    assert_eq!(changed + outfits, total);
    let after = economy::inventory(db, uid).await?;
    let current: BTreeMap<_, _> = after.iter().filter_map(|i| Some((key(i)?, i))).collect();
    for (k, old) in &owned {
        assert_eq!(current.get(k), Some(old));
    }
    eprintln!(
        "Mail: sequence rollback and {} existing weapons/outfits preserved on reload",
        owned.len()
    );
    Ok(())
}
