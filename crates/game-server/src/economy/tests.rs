use super::*;
use crate::proto::{item_info::Item, BaseItem, PackNotice};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;

#[tokio::test]
#[ignore = "Requires OFSF_DATABASE_URL with CREATE SCHEMA and original resource catalog"]
async fn postgres_native_rewards() -> Result<(), Box<dyn std::error::Error>> {
    // Catalogs and operator rules are process-scoped in a running realm.
    // Give this independent database its own realm even in the full test suite.
    if std::env::var_os("OFSF_TEST_ECONOMY_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "economy::tests::postgres_native_rewards", "--ignored", "--nocapture"])
            .env("OFSF_TEST_ECONOMY_CHILD", "1")
            .status()?;
        assert!(status.success(), "isolated economy realm failed");
        return Ok(());
    }
    let url = std::env::var("OFSF_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("econ_test_{:032x}", rand::random::<u128>());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let opts = PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(opts)
        .await?;
    let resources=std::env::var_os("OFSF_RESOURCES").map(std::path::PathBuf::from)
        .unwrap_or_else(||Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../OverField-Server/resources"));
    let runtime=crate::runtime::Runtime::open(pool.clone(),&resources).await?;
    shop::verify_stock_calendar()?;
    let mut players = Vec::new();
    for name in ["first", "second"] {
        let mut tx = pool.begin().await?;
        let uid: i64 = sqlx::query_scalar(
            "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
            VALUES($1,$1,$1,$1,'a','b') RETURNING uid",
        )
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        enroll_starter(&mut tx, uid).await?;
        enroll_starter(&mut tx, uid).await?;
        tx.commit().await?;
        players.push(uid);
    }
    let scalar = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool);
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_starter_items").await?,
        3286
    );
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_items").await?,
        0
    );
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_inventory").await?,
        6572
    );
    let get = handle(&pool, players[0], "0", 1121, 1, &[]).await?.unwrap();
    let inbox = GetMailsRsp::decode(get[0].2.as_slice())?;
    assert_eq!(inbox.mails.len(), 1);
    let count = inbox.mails[0].items.len();
    assert!(count > 300);
    let req = OperateMailsReq {
        operate_type: CLAIM,
        mail_id: 1,
    }
    .encode_to_vec();
    let mut jobs = tokio::task::JoinSet::new();
    for packet in 1..=32 {
        let uid = players[0];
        let db = pool.clone();
        let body = req.clone();
        jobs.spawn(async move { handle(&db, uid, "0", 1125, packet, &body).await });
    }
    let mut successes = 0;
    while let Some(job) = jobs.join_next().await {
        let reply = job??.unwrap();
        let m = OperateMailsRsp::decode(reply[0].2.as_slice())?;
        if m.status == OK {
            successes += 1;
            assert_eq!(m.claim_result.len(), count);
            // Large legacy letters are still claimed once. Inventory updates
            // follow the same paging contract as administrator-issued mail.
            let mut notified = 0;
            for (kind, packet, bytes) in reply.iter().skip(1).take_while(|frame| frame.0 == 1400) {
                assert_eq!((*kind, *packet), (1400, 0));
                let page = PackNotice::decode(bytes.as_slice())?;
                assert_eq!(page.items.len(), (count - notified).min(256));
                notified += page.items.len();
            }
            assert_eq!(notified, count);
        } else {
            assert_eq!(m.status, 421);
        }
    }
    assert_eq!(successes, 1);
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_claims").await?,
        1
    );
    let first = inventory(&pool, players[0]).await?;
    let second = inventory(&pool, players[1]).await?;
    let balance = |items: &[ItemDetail], id: u32| -> i64 {
        items
            .iter()
            .filter_map(|d| d.main_item.as_ref())
            .find(|m| m.item_id == id)
            .and_then(|m| {
                if let Some(Item::BaseItem(v)) = &m.item {
                    Some(v.num)
                } else {
                    None
                }
            })
            .unwrap_or(0)
    };
    let award = &inbox.mails[0].items[0];
    assert_eq!(
        balance(&first, award.item_id) - balance(&second, award.item_id),
        award.num
    );
    let user = players[0];
    let batch = [
        (
            2,
            vec![
                BaseItem {
                    item_id: 101,
                    num: 12,
                },
                BaseItem { item_id: 1, num: 7 },
            ],
        ),
        (
            3,
            vec![BaseItem {
                item_id: u32::MAX,
                num: 1,
            }],
        ),
    ];
    for (id, items) in batch {
        let m = MailBriefData {
            mail_id: id,
            items,
            ..Default::default()
        };
        sqlx::query("INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES($1,$2,$3)")
            .bind(user)
            .bind(i64::from(id))
            .bind(m.encode_to_vec())
            .execute(&pool)
            .await?;
    }
    let all = OperateMailsReq {
        operate_type: CLAIM_ALL,
        mail_id: 0,
    }
    .encode_to_vec();
    let r = handle(&pool, user, "0", 1125, 33, &all).await?.unwrap();
    assert_eq!(OperateMailsRsp::decode(r[0].2.as_slice())?.status, 12);
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_claims").await?,
        1
    );
    let one = OperateMailsReq {
        operate_type: CLAIM,
        mail_id: 2,
    }
    .encode_to_vec();
    let r = handle(&pool, user, "0", 1125, 34, &one).await?.unwrap();
    assert_eq!(
        r.iter().map(|x| x.0).collect::<Vec<_>>(),
        [1126, 1400, 1520]
    );
    let exp: i64 = sqlx::query_scalar("SELECT exp FROM of_native_players WHERE uid=$1")
        .bind(user)
        .fetch_one(&pool)
        .await?;
    assert_eq!(exp, 207);
    assert_eq!(
        balance(&inventory(&pool, user).await?, 101),
        balance(&first, 101) + 12
    );
    let existing = inventory(&pool, user).await?;
    let tickets = balance(&existing, 104);
    let supply = MailBriefData {
        mail_id: 4,
        items: vec![BaseItem {
            item_id: 104,
            num: 20,
        }],
        ..Default::default()
    };
    sqlx::query("INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES($1,4,$2)")
        .bind(user)
        .bind(supply.encode_to_vec())
        .execute(&pool)
        .await?;
    handle(
        &pool,
        user,
        "0",
        1125,
        50,
        &OperateMailsReq {
            operate_type: CLAIM,
            mail_id: 4,
        }
        .encode_to_vec(),
    )
    .await?;
    sqlx::query("INSERT INTO of_native_econ_recruit VALUES($1,2000,0,69,9,false)")
        .bind(user)
        .execute(&pool)
        .await?;
    let ten = crate::proto::GachaReq {
        gacha_id: 2000,
        is_single: false,
    }
    .encode_to_vec();
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let p = pool.clone();
        let body = ten.clone();
        jobs.spawn(async move {
            recruit(&p, user, "0", 1445, 51, &body, "national", "", Some(9999)).await
        });
    }
    let mut first_reply = None;
    let mut published = 0;
    while let Some(job) = jobs.join_next().await {
        let out = job??.unwrap();
        published += usize::from(out.len() == 2);
        let raw = &out.last().unwrap().2;
        if let Some(prior) = &first_reply {
            assert_eq!(prior, raw)
        } else {
            first_reply = Some(raw.clone())
        }
    }
    assert_eq!(published, 1);
    let draw = crate::proto::GachaRsp::decode(first_reply.unwrap().as_slice())?;
    assert_eq!((draw.status, draw.items.len()), (OK, 10));
    let first = draw.items[0].main_item.as_ref().unwrap();
    assert!(matches!(&first.item, Some(Item::Character(_))));
    assert!(catalog::get()?.items[&first.item_id].quality >= 4);
    assert_eq!(draw.info.unwrap().gacha_times, 10);
    assert_eq!(balance(&inventory(&pool, user).await?, 104), tickets + 10);
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_recruit_log").await?,
        10
    );
    let history = crate::proto::GachaRecordReq {
        gacha_id: 2000,
        page: 2,
    }
    .encode_to_vec();
    let r = recruit(
        &pool,
        user,
        "0",
        1449,
        52,
        &history,
        "national",
        "",
        Some(9999),
    )
    .await?
    .unwrap();
    let h = crate::proto::GachaRecordRsp::decode(r[0].2.as_slice())?;
    assert_eq!((h.total_page, h.records.len()), (2, 5));
    let denied = recruit(
        &pool,
        user,
        "0",
        1445,
        53,
        &crate::proto::GachaReq {
            gacha_id: 905000,
            is_single: false,
        }
        .encode_to_vec(),
        "2026-10-24-12-00-58",
        "",
        Some(9999),
    )
    .await?
    .unwrap();
    assert_ne!(
        crate::proto::GachaRsp::decode(denied[0].2.as_slice())?.status,
        OK
    );
    let mut tx = pool.begin().await?;
    let imported:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier) VALUES('import','import','import','import','a','b') RETURNING uid").fetch_one(&mut *tx).await?;
    let hero = crate::proto::Character {
        character_id: 101001,
        ..Default::default()
    };
    use base64::Engine;
    let snapshot = serde_json::json!({"items":[],"instances":[],"mails":[],"characters":[[101001,base64::engine::general_purpose::STANDARD.encode(hero.encode_to_vec())]],"got_ids":[101001],"instance_high":4567,
        "gacha_records":[[9,2000,101,1003,"draw",false,"[]"],[3,2000,101001,900,null,null,null],[6,7100,105,999,null,null,null]],
        "gacha_guarantees":[[2000,37]],"gacha_picks":[[7100,105]]});
    seed_role(&mut tx, imported, &snapshot).await?;
    let stored: (i64, i32, i32) = sqlx::query_as(
        "SELECT pulls,misses,sr_misses FROM of_native_econ_recruit WHERE uid=$1 AND pool=2000",
    )
    .bind(imported)
    .fetch_one(&mut *tx)
    .await?;
    assert_eq!(stored.0, 2);
    assert_eq!(stored.1, 37);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT picked_item FROM of_native_econ_recruit WHERE uid=$1 AND pool=7100"
        )
        .bind(imported)
        .fetch_one(&mut *tx)
        .await?,
        105
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT high FROM of_native_econ_instance_watermark WHERE uid=$1"
        )
        .bind(imported)
        .fetch_one(&mut *tx)
        .await?,
        4567
    );
    assert_eq!(sqlx::query_scalar::<_,bool>("SELECT detail IS NULL AND source_origin='draw' AND source_extras='[]'::jsonb AND NOT source_is_new FROM of_native_econ_recruit_log WHERE uid=$1 AND source_record_id=9").bind(imported).fetch_one(&mut *tx).await?,true);
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT source_record_id FROM of_native_econ_recruit_log WHERE uid=$1 AND pool=2000 ORDER BY seq").bind(imported).fetch_all(&mut *tx).await?,[3,9]);
    tx.rollback().await?;
    assert!(handle(&pool, user, "9", 1125, 91, &one).await.is_err());
    sqlx::raw_sql("CREATE FUNCTION inject_abort() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RAISE EXCEPTION 'test commit fault';END$$;
        CREATE CONSTRAINT TRIGGER test_fault AFTER INSERT ON of_native_econ_recruit_log DEFERRABLE INITIALLY DEFERRED
        FOR EACH ROW EXECUTE FUNCTION inject_abort()").execute(&pool).await?;
    assert!(
        recruit(&pool, user, "0", 1445, 54, &ten, "national", "", Some(9999))
            .await
            .is_err()
    );
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_recruit_log").await?,
        10
    );
    assert_eq!(balance(&inventory(&pool, user).await?, 104), tickets + 10);
    sqlx::query("DROP TRIGGER test_fault ON of_native_econ_recruit_log")
        .execute(&pool)
        .await?;
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, user, &[(104, 100), (105, 100)], false).await?;
    tx.commit().await?;
    let editions = [
        ("4600-01-01-00-00-00", false, false),
        ("4800-01-01-00-00-00", true, false),
        ("5000-01-01-00-00-00", true, true),
        ("6600-01-01-00-00-00", false, false),
        ("6800-01-01-00-00-00", true, false),
        ("7000-01-01-00-00-00", true, true),
    ];
    for (edition, morning, evening) in editions {
        let frames = recruit(&pool, user, "0", 1443, 68, &[], edition, "", Some(9999))
            .await?
            .unwrap();
        let all = crate::proto::GachaListRsp::decode(frames[0].2.as_slice())?;
        assert_eq!(all.gachas[0].gacha_id, 2000);
        assert_eq!(all.gachas.iter().any(|b| b.gacha_id == 903000), morning);
        assert_eq!(all.gachas.iter().any(|b| b.gacha_id == 5000), evening);
    }
    let at = |id, single| {
        crate::proto::GachaReq {
            gacha_id: id,
            is_single: single,
        }
        .encode_to_vec()
    };
    let steam = "6200-01-01-00-00-00";
    let steam_list = recruit(&pool, user, "0", 1443, 69, &[], steam, "", Some(9999))
        .await?
        .unwrap();
    let steam_list = crate::proto::GachaListRsp::decode(steam_list[0].2.as_slice())?;
    assert!(steam_list.gachas.iter().any(|b| b.gacha_id == 3002));
    assert!(!steam_list.gachas.iter().any(|b| b.gacha_id == 9000));
    let steam_draw = recruit(
        &pool,
        user,
        "0",
        1445,
        70,
        &at(3002, true),
        steam,
        "",
        Some(9999),
    )
    .await?
    .unwrap();
    assert_eq!(
        crate::proto::GachaRsp::decode(steam_draw.last().unwrap().2.as_slice())?.status,
        OK
    );
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_recruit_log WHERE pool=10003002").await?,
        1
    );
    let choose = crate::proto::ChooseGachaReq {
        gacha_id: 9000,
        choose_gacha_pool: 3000,
    }
    .encode_to_vec();
    let chosen = recruit(&pool, user, "0", 4543, 71, &choose, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::ChooseGachaRsp::decode(chosen[0].2.as_slice())?.choose_gacha_pool,
        3000
    );
    let choice_draw = recruit(
        &pool,
        user,
        "0",
        1445,
        72,
        &at(9000, true),
        "",
        "",
        Some(9999),
    )
    .await?
    .unwrap();
    assert_eq!(
        crate::proto::GachaRsp::decode(choice_draw.last().unwrap().2.as_slice())?
            .info
            .unwrap()
            .choose_pool_id,
        3000
    );
    let outdated = recruit(&pool, user, "1", 1445, 51, &ten, "", "", Some(9999)).await;
    assert!(outdated.is_err());
    sqlx::query("UPDATE of_native_players SET epoch=1 WHERE uid=$1")
        .bind(user)
        .execute(&pool)
        .await?;
    assert!(
        recruit(&pool, user, "0", 1445, 51, &ten, "", "", Some(9999))
            .await
            .is_err()
    );
    let fresh = recruit(&pool, user, "1", 1445, 51, &ten, "", "", Some(9999))
        .await?
        .unwrap();
    assert!(fresh.iter().any(|f| f.0 == 1400));
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_recruit_receipts WHERE packet=51").await?,
        2
    );
    sqlx::query(
        "INSERT INTO of_native_intro(uid,step) VALUES($1,3) ON CONFLICT(uid) DO UPDATE SET step=3",
    )
    .bind(user)
    .execute(&pool)
    .await?;
    let ordinary = recruit(
        &pool,
        user,
        "1",
        1445,
        73,
        &at(2000, true),
        "",
        "",
        Some(100),
    )
    .await?
    .unwrap();
    assert_eq!(
        ordinary.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 1446]
    );
    let lesson = recruit(
        &pool,
        user,
        "1",
        1445,
        74,
        &at(2000, true),
        "",
        "",
        Some(9999),
    )
    .await?
    .unwrap();
    assert_eq!(
        lesson.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 1718, 1446]
    );
    assert_eq!(
        crate::proto::GachaRsp::decode(lesson[2].2.as_slice())?.items[0]
            .main_item
            .as_ref()
            .unwrap()
            .item_id,
        102001
    );
    assert_eq!(
        recruit(
            &pool,
            user,
            "1",
            1445,
            74,
            &at(2000, true),
            "",
            "",
            Some(9999)
        )
        .await?
        .unwrap()
        .len(),
        1
    );
    sqlx::query("UPDATE of_native_econ_recruit SET pulls=300 WHERE uid=$1 AND pool=2000")
        .bind(user)
        .execute(&pool)
        .await?;
    let pick = crate::proto::GachaFullPickReq {
        gacha_id: 2000,
        item_id: 302002,
    }
    .encode_to_vec();
    let award = recruit(&pool, user, "1", 1447, 75, &pick, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::GachaFullPickRsp::decode(award.last().unwrap().2.as_slice())?
            .item
            .len(),
        1
    );
    let again = recruit(&pool, user, "1", 1447, 76, &pick, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::GachaFullPickRsp::decode(again[0].2.as_slice())?.status,
        207
    );
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, user, &[(107, 8000)], false).await?;
    tx.commit().await?;
    let select = crate::proto::OptionalUpPoolItemReq {
        gacha_id: 4000,
        poo_id: 40003,
        item_id: 1103506,
    }
    .encode_to_vec();
    let wish = recruit(&pool, user, "1", 2207, 80, &select, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::OptionalUpPoolItemRsp::decode(wish[0].2.as_slice())?
            .info
            .unwrap()
            .optional_up_item,
        1103506
    );
    sqlx::query("UPDATE of_native_econ_fashion_wishes SET misses=100 WHERE uid=$1")
        .bind(user)
        .execute(&pool)
        .await?;
    let funds = balance(&inventory(&pool, user).await?, 107);
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let p = pool.clone();
        let raw = at(4000, false);
        jobs.spawn(async move { recruit(&p, user, "1", 1445, 81, &raw, "", "", Some(9999)).await });
    }
    let mut published = 0;
    while let Some(job) = jobs.join_next().await {
        let f = job??.unwrap();
        published += usize::from(f.len() == 2);
        let ten = crate::proto::GachaRsp::decode(f.last().unwrap().2.as_slice())?;
        assert_eq!(ten.items.len(), 10);
        assert!(ten
            .items
            .iter()
            .any(|d| matches!(d.main_item.as_ref().unwrap().item, Some(Item::Outfit(_)))));
        let wished = ten
            .items
            .iter()
            .find(|d| d.main_item.as_ref().unwrap().item_id == 1103506)
            .unwrap();
        let Some(Item::Weapon(w)) = &wished.main_item.as_ref().unwrap().item else {
            panic!("missing wished weapon")
        };
        assert!(
            w.instance_id > 0
                && w.level > 0
                && w.property_index > 0
                && w.star == 1
                && w.attack <= 100
        );
    }
    assert_eq!(published, 1);
    assert_eq!(balance(&inventory(&pool, user).await?, 107), funds - 3600);
    assert_eq!(
        scalar("SELECT count(*) FROM of_native_econ_recruit_log WHERE pool=4000").await?,
        10
    );
    let mut tx = pool.begin().await?;
    assert!(import_recruit_policy(
        &mut tx,
        Some(r#"{"pools":[{"id":2000,"pity":70,"enabled":true,"weights":{"100":99}}]}"#),
        false
    )
    .await
    .is_err());
    let custom = r#"{"pools":[{"id":2000,"pity":39,"enabled":true,"weights":{"400":10000}},{"id":4000,"pity":10,"enabled":false,"weights":{"40004":10000}}]}"#;
    import_recruit_policy(&mut tx, Some(custom), true).await?;
    import_recruit_policy(&mut tx, Some(custom), true).await?;
    assert!(import_recruit_policy(&mut tx, None, false).await.is_err());
    tx.rollback().await?;
    let mut shuffled: Vec<_> = (0..12).collect();
    shop_shuffle::shuffle("1000001:20611:d20792", &mut shuffled);
    assert_eq!(shuffled, [9, 10, 11, 8, 7, 1, 6, 5, 4, 3, 0, 2]);
    let view = handle(
        &pool,
        user,
        "1",
        1675,
        85,
        &crate::proto::ShopInfoReq { shop_id: 600 }.encode_to_vec(),
    )
    .await?
    .unwrap();
    assert!(crate::proto::ShopInfoRsp::decode(view[0].2.as_slice())?
        .grids
        .iter()
        .any(|g| g.grid_id == 2));
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, user, &[(111, 100)], false).await?;
    tx.commit().await?;
    let prior = inventory(&pool, user).await?;
    let buy = crate::proto::ShopBuyReq {
        shop_id: 600,
        grid_id: 2,
        buy_times: 2,
        item_id: 104,
    }
    .encode_to_vec();
    let mut orders = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let db = pool.clone();
        let body = buy.clone();
        orders.spawn(async move { handle(&db, user, "1", 1677, 86, &body).await });
    }
    let mut notices = 0;
    while let Some(job) = orders.join_next().await {
        let frames = job??.unwrap();
        notices += usize::from(frames.len() == 2);
        let receipt = crate::proto::ShopBuyRsp::decode(frames.last().unwrap().2.as_slice())?;
        assert_eq!(receipt.status, OK);
        assert_eq!(receipt.grids.unwrap().buy_times, 2);
    }
    assert_eq!(notices, 1);
    let updated = inventory(&pool, user).await?;
    assert_eq!(balance(&updated, 104), balance(&prior, 104) + 2);
    assert_eq!(balance(&updated, 111), balance(&prior, 111) - 30);
    let invalid = crate::proto::ShopBuyReq {
        shop_id: 600,
        grid_id: 2,
        buy_times: 1001,
        item_id: 104,
    }
    .encode_to_vec();
    let rejected = handle(&pool, user, "1", 1677, 87, &invalid).await?.unwrap();
    assert_eq!(
        crate::proto::ShopBuyRsp::decode(rejected[0].2.as_slice())?.status,
        493
    );
    use crate::proto::{
        ActivityKoiUseItemReq, ActivityKoiUseItemRsp, CreatePayOrderReq, CreatePayOrderRsp,
        MonthCardRewardRsp, PaySendGoodsNotice, ReceiveMailNotice, UseRedemptionCodeReq,
        UseRedemptionCodeRsp,
    };
    let promo = |code: &str| UseRedemptionCodeReq { code: code.into() }.encode_to_vec();
    let gems = promo("OFGEMS");
    let letters = handle(&pool, user, "1", 2151, 90, &gems).await?.unwrap();
    assert_eq!(letters.iter().filter(|f| f.0 == 1128).count(), 6);
    assert_eq!(
        UseRedemptionCodeRsp::decode(letters.last().unwrap().2.as_slice())?.status,
        OK
    );
    let m = ReceiveMailNotice::decode(letters[0].2.as_slice())?
        .mail
        .unwrap();
    let retried = handle(&pool, user, "1", 2151, 90, &gems).await?.unwrap();
    assert_eq!(&retried, &letters[letters.len() - 1..]);
    let claim_offer = |id| {
        OperateMailsReq {
            operate_type: CLAIM,
            mail_id: id,
        }
        .encode_to_vec()
    };
    let before = balance(&inventory(&pool, user).await?, 108);
    let claimed = handle(&pool, user, "1", 1125, 91, &claim_offer(m.mail_id))
        .await?
        .unwrap();
    assert_eq!(OperateMailsRsp::decode(claimed[0].2.as_slice())?.status, OK);
    assert_eq!(balance(&inventory(&pool, user).await?, 108) - before, 120);
    let order = |shop_id, grid_id| {
        CreatePayOrderReq {
            shop_id,
            grid_id,
            ..Default::default()
        }
        .encode_to_vec()
    };
    let paid = handle(&pool, user, "1", 2101, 92, &order(100, 1))
        .await?
        .unwrap();
    assert_eq!(
        CreatePayOrderRsp::decode(paid[0].2.as_slice())?.status,
        1451
    );
    assert_eq!(
        paid.iter().map(|p| p.0).collect::<Vec<_>>(),
        [2102, 1400, 2104]
    );
    assert_eq!(
        PaySendGoodsNotice::decode(paid[2].2.as_slice())?
            .grids
            .unwrap()
            .buy_times,
        2
    );
    let repeat = handle(&pool, user, "1", 2101, 92, &order(100, 1))
        .await?
        .unwrap();
    assert_eq!(paid.last(), repeat.last());
    assert_eq!(balance(&inventory(&pool, user).await?, 108) - before, 180);
    let month = handle(&pool, user, "1", 2151, 93, &promo("OFMONTH"))
        .await?
        .unwrap();
    let sub = ReceiveMailNotice::decode(month[0].2.as_slice())?
        .mail
        .unwrap();
    let received = handle(&pool, user, "1", 1125, 94, &claim_offer(sub.mail_id))
        .await?
        .unwrap();
    assert!(received.iter().any(|f| f.0 == 2126));
    let old = balance(&inventory(&pool, user).await?, 102);
    let daily = handle(&pool, user, "1", 2309, 95, &[]).await?.unwrap();
    assert_eq!(
        MonthCardRewardRsp::decode(daily.last().unwrap().2.as_slice())?.status,
        OK
    );
    let duplicate = handle(&pool, user, "1", 2309, 96, &[]).await?.unwrap();
    assert_eq!(
        MonthCardRewardRsp::decode(duplicate.last().unwrap().2.as_slice())?.status,
        1760
    );
    assert_eq!(month_snapshot(&pool, user).await?.unwrap().1, 1);
    let login = staged_login(&pool, user, 1, "", "").await?;
    let days = crate::proto::ActivityGiftDataNotice::decode(login[0].2.as_slice())?;
    assert!(days
        .info
        .iter()
        .any(|s| s.activity_id == 3001 && !s.has_buy));
    let claim_stage = |achieve_id| {
        crate::proto::ActivityGiftRewardReq {
            achieve_id,
            activity_id: 3001,
        }
        .encode_to_vec()
    };
    let staged = handle(&pool, user, "1", 2101, 101, &order(10000, 1))
        .await?
        .unwrap();
    assert!(staged.iter().any(|v| v.0 == 2140));
    let ent = staged.iter().find(|v| v.0 == 2124).unwrap();
    assert!(crate::proto::ActivityGiftDataNotice::decode(ent.2.as_slice())?.info[0].has_buy);
    let again = handle(&pool, user, "1", 2101, 102, &order(10000, 1))
        .await?
        .unwrap();
    assert_eq!(
        CreatePayOrderRsp::decode(again[0].2.as_slice())?.status,
        1507
    );
    let amt = balance(&inventory(&pool, user).await?, 110);
    let stage = handle(&pool, user, "1", 2121, 103, &claim_stage(80300101))
        .await?
        .unwrap();
    assert_eq!(
        stage.iter().map(|v| v.0).collect::<Vec<_>>(),
        [1400, 2124, 2122]
    );
    assert_eq!(
        crate::proto::ActivityGiftRewardRsp::decode(stage.last().unwrap().2.as_slice())?.status,
        OK
    );
    assert_eq!(balance(&inventory(&pool, user).await?, 110), amt + 5);
    let again = handle(&pool, user, "1", 2121, 103, &claim_stage(80300101))
        .await?
        .unwrap();
    assert_eq!(&again, &stage[stage.len() - 1..]);
    let again = handle(&pool, user, "1", 2121, 104, &claim_stage(80300101))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::ActivityGiftRewardRsp::decode(again[0].2.as_slice())?.status,
        1506
    );
    let soon = handle(&pool, user, "1", 2121, 105, &claim_stage(80300102))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::ActivityGiftRewardRsp::decode(soon[0].2.as_slice())?.status,
        2
    );
    sqlx::query(
        "UPDATE of_native_econ_event_days SET last_day=last_day-1 WHERE uid=$1 AND activity=3001",
    )
    .bind(user)
    .execute(&pool)
    .await?;
    let day2 = handle(&pool, user, "1", 2121, 106, &claim_stage(80300102))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::ActivityGiftRewardRsp::decode(day2.last().unwrap().2.as_slice())?.status,
        OK
    );
    assert_eq!(balance(&inventory(&pool, user).await?, 102) - old, 90);
    let mut tx = pool.begin().await?;
    import_offer_policy(
        &mut tx,
        &serde_json::json!({"event_policy":{"mode":"permanent","events":[{"id":10000,"enabled":true}]}}),
    )
    .await?;
    tx.commit().await?;
    let live = offer_login(&pool, user, 1, "", "").await?;
    assert_eq!(
        live.iter().map(|p| p.0).collect::<Vec<_>>(),
        [1982,1984,2634,4500,2124,4518,2256,1720,2251,2256,1720,2251,1720,4510,1720,1994,1720,1994,1720,1994,2138,1720,1990]
    );
    let pass_info =
        crate::proto::ActivityBattlePassInfoNotice::decode(live.iter().find(|p|p.0==2138).unwrap().2.as_slice())?;
    let newcomer=crate::proto::ActivityQuestDataNotice::decode(live.last().unwrap().2.as_slice())?;
    assert!(newcomer.info.iter().any(|entry|entry.activity_id==1001));
    let sign = crate::proto::ActivitySignInDataNotice::decode(
        live.iter().find(|p| p.0 == 1984).unwrap().2.as_slice(),
    )?;
    let day = sign.info.iter().find(|v| v.activity_id == 2001).unwrap();
    assert_eq!((day.login_day, day.reward_id), (1, 0));
    assert!(day.open_time > 0 && day.close_time > day.open_time);
    let req = |n| {
        crate::proto::ActivitySignInReq {
            activity_id: 2001,
            day: n,
        }
        .encode_to_vec()
    };
    let sign = handle(&pool, user, "1", 1985, 819, &req(1)).await?.unwrap();
    let claimed = crate::proto::ActivitySignInRsp::decode(sign.last().unwrap().2.as_slice())?;
    assert_eq!((claimed.status, claimed.day, claimed.reward_id), (OK, 1, 2));
    assert!(
        matches!(claimed.rewards[0].main_item.as_ref().unwrap().item.as_ref(),Some(Item::BaseItem(b)) if b.item_id==104 && b.num==2)
    );
    let replay = handle(&pool, user, "1", 1985, 819, &req(1)).await?.unwrap();
    assert_eq!(replay, [sign.last().unwrap().clone()]);
    let prior = handle(&pool, user, "1", 1985, 820, &req(1)).await?.unwrap();
    assert_eq!(
        crate::proto::ActivitySignInRsp::decode(prior[0].2.as_slice())?.status,
        207
    );
    let early = handle(&pool, user, "1", 1985, 821, &req(2)).await?.unwrap();
    assert_eq!(
        crate::proto::ActivitySignInRsp::decode(early[0].2.as_slice())?.status,
        2
    );
    assert!(pass_info
        .info
        .iter()
        .any(|x| x.activity_id == 10000 && !x.has_buy));
    native_regular(&pool, user).await?;
    shop::native_sandbag(&pool).await?;
    shop::native_referrals(&pool).await?;
    let pass_offer = handle(&pool, user, "1", 2151, 111, &promo("OFPASS"))
        .await?
        .unwrap();
    assert_eq!(
        UseRedemptionCodeRsp::decode(pass_offer.last().unwrap().2.as_slice())?.status,
        OK
    );
    let letter = ReceiveMailNotice::decode(pass_offer[0].2.as_slice())?
        .mail
        .unwrap();
    let purchased = handle(&pool, user, "1", 1125, 112, &claim_offer(letter.mail_id))
        .await?
        .unwrap();
    assert_eq!(
        OperateMailsRsp::decode(purchased[0].2.as_slice())?.status,
        OK
    );
    assert!(purchased.iter().any(|p| p.0 == 2130));
    let cash = balance(&inventory(&pool, user).await?, 102);
    let purchase = crate::proto::ActivityBattlePassBuyExpReq {
        activity_battle_pass_id: 10000,
    }
    .encode_to_vec();
    let xp = handle(&pool, user, "1", 2131, 113, &purchase)
        .await?
        .unwrap();
    let progress =
        crate::proto::ActivityBattlePassBuyExpRsp::decode(xp.last().unwrap().2.as_slice())?;
    assert_eq!(
        (progress.status, progress.battle_pass_lv, progress.total_exp),
        (OK, 1, 1000)
    );
    let old = handle(&pool, user, "1", 2131, 113, &purchase)
        .await?
        .unwrap();
    assert_eq!(old.last(), xp.last());
    assert_eq!(balance(&inventory(&pool, user).await?, 102), cash - 50);
    let tier = |free| {
        crate::proto::GetActivityBattlePassLevelRewardReq {
            activity_battle_pass_id: 10000,
            level: 1,
            is_get_free_reward: free,
        }
        .encode_to_vec()
    };
    let free = handle(&pool, user, "1", 2133, 114, &tier(true))
        .await?
        .unwrap();
    let free = crate::proto::GetActivityBattlePassLevelRewardRsp::decode(
        free.last().unwrap().2.as_slice(),
    )?;
    assert_eq!(free.status, OK);
    assert_eq!(free.rewards[0].main_item.as_ref().unwrap().item_id, 101);
    let paid = handle(&pool, user, "1", 2133, 115, &tier(false))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::GetActivityBattlePassLevelRewardRsp::decode(
            paid.last().unwrap().2.as_slice()
        )?
        .rewards[0]
            .main_item
            .as_ref()
            .unwrap()
            .item_id,
        4200452
    );
    let old = handle(&pool, user, "1", 2133, 116, &tier(true))
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::GetActivityBattlePassLevelRewardRsp::decode(old[0].2.as_slice())?.status,
        1504
    );
    let login_goal = crate::proto::GetActivityBattlePassQuestRewardReq {
        activity_battle_pass_id: 10000,
        achieve_id: 80200100,
    }
    .encode_to_vec();
    let daily = handle(&pool, user, "1", 2135, 117, &login_goal)
        .await?
        .unwrap();
    let daily = crate::proto::GetActivityBattlePassQuestRewardRsp::decode(
        daily.last().unwrap().2.as_slice(),
    )?;
    assert_eq!(
        (daily.status, daily.add_exp, daily.current_total_exp),
        (OK, 200, 1200)
    );
    let old = handle(&pool, user, "1", 2135, 118, &login_goal)
        .await?
        .unwrap();
    assert_eq!(
        crate::proto::GetActivityBattlePassQuestRewardRsp::decode(
            old.last().unwrap().2.as_slice()
        )?
        .status,
        1501
    );
    assert_eq!(
        koi_sync(&pool, user, 1)
            .await?
            .iter()
            .map(|f| f.0)
            .collect::<Vec<_>>(),
        [4518]
    );
    let funded = handle(&pool, user, "1", 2101, 97, &order(100, 2))
        .await?
        .unwrap();
    assert!(funded.iter().any(|f| f.0 == 4518));
    let other = players[1];
    for (shop, item) in [(201, 127), (202, 128)] {
        let minted = handle(&pool, other, "0", 2101, shop, &order(shop, 1))
            .await?
            .unwrap();
        assert_eq!(
            CreatePayOrderRsp::decode(minted[0].2.as_slice())?.status,
            1451
        );
        let old = balance(&inventory(&pool, other).await?, item);
        let msg = crate::proto::ItemUseReq {
            item_id: item,
            num: 1,
            choose_item_id: 0,
        }
        .encode_to_vec();
        let activated = handle(&pool, other, "0", 1959, shop + 10, &msg)
            .await?
            .unwrap();
        assert_eq!(
            crate::proto::ItemUseRsp::decode(activated.last().unwrap().2.as_slice())?.status,
            OK
        );
        assert!(activated
            .iter()
            .any(|v| v.0 == if item == 127 { 2126 } else { 2138 }));
        assert_eq!(balance(&inventory(&pool, other).await?, item), old - 1);
        let duplicate = handle(&pool, other, "0", 1959, shop + 10, &msg)
            .await?
            .unwrap();
        assert_eq!(duplicate.last(), activated.last());
    }
    let denied = handle(&pool, other, "0", 2101, 122, &order(100000, 1))
        .await?
        .unwrap();
    assert_eq!(
        CreatePayOrderRsp::decode(denied[0].2.as_slice())?.status,
        1505
    );
    let ticket = balance(&inventory(&pool, user).await?, 6044);
    assert!(ticket >= 1);
    let exchange = ActivityKoiUseItemReq {
        num: 1,
        activity_id: 260326180,
    }
    .encode_to_vec();
    let codes = handle(&pool, user, "1", 4519, 98, &exchange)
        .await?
        .unwrap();
    assert_eq!(
        codes.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 4518, 4520]
    );
    let code = ActivityKoiUseItemRsp::decode(codes.last().unwrap().2.as_slice())?;
    assert_eq!(code.status, OK);
    assert_eq!(code.codes[0].len(), 8);
    let dup = handle(&pool, user, "1", 4519, 98, &exchange)
        .await?
        .unwrap();
    assert_eq!(&dup, &codes[codes.len() - 1..]);
    assert_eq!(balance(&inventory(&pool, user).await?, 6044), ticket - 1);
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, user, &[(6044, 3)], false).await?;
    sqlx::query("UPDATE of_native_econ_event_policy SET settings=NULL")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE of_native_econ_koi SET expires=0 WHERE uid=$1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let old = inventory(&pool, user).await?;
    assert_eq!(
        koi_sync(&pool, user, 1)
            .await?
            .iter()
            .map(|f| f.0)
            .collect::<Vec<_>>(),
        [1400]
    );
    assert!(koi_sync(&pool, user, 1).await?.is_empty());
    let after = inventory(&pool, user).await?;
    assert_eq!(balance(&after, 6044), 0);
    assert_eq!(
        balance(&after, 102) - balance(&old, 102),
        10 * balance(&old, 6044)
    );
    migrated_first_character(&pool).await?;
    inventory_boxes(&pool).await?;
    native_wheels(&pool, user).await?;
    gear::gallery_claims_regression(&pool).await?;
    life::pictorial_regression(&pool).await?;
    treasure::illustration_regression(&pool).await?;
    drop(runtime);
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    Ok(())
}

async fn native_regular(pool: &PgPool, reference: i64) -> Result<(), Box<dyn std::error::Error>> {
    use crate::proto::{
        ActivityRegularDataNotice as Panels, ActivityRegularRewardReq as Q,
        ActivityRegularRewardRsp as R, ActivityUploadWishTxtReq as Write,
        ActivityUploadWishTxtRsp as Saved,
    };
    let request = |event, pool, goal| {
        Q {
            activity_id: event,
            pool_type: pool,
            param: goal,
        }
        .encode_to_vec()
    };
    let mut tx = pool.begin().await?;
    let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,main_snapshot) VALUES('reg','reg','reg','reg','a','b',decode('','hex')) RETURNING uid").fetch_one(&mut *tx).await?;
    seed_role(&mut tx,uid,&serde_json::json!({"mails":[],"items":[],"instances":[],"login_days":[[260326131,0,59,1]],"wish_text":[["260326131","愿望"]],"regular_counts":[["4004","",2,6030,9]],"regular_claims":["4004::80400452"]})).await?;
    tx.commit().await?;
    let wish = request(260326131, 3, 80509201);
    let early = regular_request(pool, reference, 1, 1995, 801, &wish, "", "").await?;
    assert_eq!(R::decode(early.last().unwrap().2.as_slice())?.status, 2);
    let views = offer_login(pool, uid, 0, "", "").await?;
    let panels = views
        .iter()
        .filter(|p| p.0 == 1994)
        .map(|p| Panels::decode(p.2.as_slice()))
        .collect::<Result<Vec<_>, _>>()?;
    assert!(panels
        .iter()
        .flat_map(|p| &p.info)
        .any(|i| i.activity_id == 260326131 && i.param1));
    let changed = Write {
        activity_id: 260326131,
        txt: "星光".into(),
    }
    .encode_to_vec();
    let txt = regular_request(pool, uid, 0, 4515, 1, &changed, "", "").await?;
    assert_eq!(
        txt.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1720, 1994, 4516]
    );
    assert_eq!(Saved::decode(txt.last().unwrap().2.as_slice())?.txt, "星光");
    let won = regular_request(pool, uid, 0, 1995, 2, &wish, "", "").await?;
    assert_eq!(
        R::decode(won.last().unwrap().2.as_slice())?.rewards.len(),
        3
    );
    let again = regular_request(pool, uid, 0, 1995, 3, &wish, "", "").await?;
    assert_eq!(R::decode(again.last().unwrap().2.as_slice())?.status, 207);
    let dessert = request(4008, 1, 80400801);
    let won = regular_request(pool, uid, 0, 1995, 4, &dessert, "", "").await?;
    assert_eq!(
        won.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 1720, 1994, 1996]
    );
    assert_eq!(R::decode(won[3].2.as_slice())?.rewards.len(), 3);
    let repeated = regular_request(pool, uid, 0, 1995, 4, &dessert, "", "").await?;
    assert_eq!(repeated, vec![won[3].clone()]);
    let repeated = regular_request(pool, uid, 0, 1995, 5, &dessert, "", "").await?;
    let refreshed = R::decode(repeated.last().unwrap().2.as_slice())?;
    assert_eq!(refreshed.status, OK);
    assert!(refreshed.rewards.is_empty());
    let goal = request(4004, 3, 80400451);
    let too_soon = regular_request(pool, uid, 0, 1995, 6, &goal, "", "").await?;
    assert_eq!(R::decode(too_soon.last().unwrap().2.as_slice())?.status, 3);
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, 0).await?;
    let progress = regular_record(&mut tx, uid, 2, 1, Some(6030), false).await?;
    tx.commit().await?;
    let updated = crate::proto::AchieveNotice::decode(progress[0].2.as_slice())?;
    assert!(updated
        .achieves
        .iter()
        .any(|row| row.achieve_id == 80400451 && row.count == 10));
    let earned = regular_request(pool, uid, 0, 1995, 6, &goal, "", "").await?;
    let result = R::decode(earned.last().unwrap().2.as_slice())?;
    assert_eq!(result.status, OK);
    assert!(!result.rewards.is_empty());
    let old = regular_request(pool, uid, 0, 1995, 7, &request(4004, 3, 80400452), "", "").await?;
    let old = R::decode(old.last().unwrap().2.as_slice())?;
    assert_eq!(old.status, OK);
    assert!(old.rewards.is_empty());
    Ok(())
}

async fn native_wheels(pool: &PgPool, reference: i64) -> Result<(), Box<dyn std::error::Error>> {
    use crate::proto::{
        ActivityTurntableDataNotice as Notice, ActivityTurntableDrawReq as Draw,
        ActivityTurntableDrawRsp as Reply, ActivityTurntableRecordReq, ActivityTurntableRecordRsp,
    };
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE of_native_econ_event_policy SET settings=NULL")
        .execute(&mut *tx)
        .await?;
    let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,main_snapshot) VALUES('wh','wh','wh','wh','a','b',decode('','hex')) RETURNING uid").fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let logged = offer_login(pool, reference, 1, "", "").await?;
    let data = Notice::decode(logged.iter().find(|r| r.0 == 2634).unwrap().2.as_slice())?;
    assert_eq!(data.activities.len(), 50);
    let original = data
        .activities
        .iter()
        .find(|a| a.activity_id == 7001)
        .unwrap();
    let mut imported = vec![];
    for c in original.items.values() {
        let left = match c.index {
            1 => 1,
            12 => 1,
            13 => 8,
            _ => 0,
        };
        for _ in 0..(c.remain_count - left) {
            imported.push(serde_json::json!([
                7001,
                imported.len() + 1,
                c.index,
                c.item_id,
                c.item_num,
                100,
                true
            ]));
        }
    }
    let mut tx = pool.begin().await?;
    seed_role(
        &mut tx,
        uid,
        &serde_json::json!({"mails":[],"items":[],"instances":[],"wheel_draws":imported}),
    )
    .await?;
    story_grant(
        &mut tx,
        uid,
        &[(108, 294), (126, 9), (101, i64::from(u32::MAX))],
        false,
    )
    .await?;
    tx.commit().await?;
    let req = |id, times| {
        Draw {
            activity_id: id,
            draw_times: times,
        }
        .encode_to_vec()
    };
    let ten = req(7001, 10);
    let result = handle(pool, uid, "0", 2635, 1, &ten).await?.unwrap();
    assert_eq!(Reply::decode(result[0].2.as_slice())?.status, 13);
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, uid, &[(126, 1)], false).await?;
    tx.commit().await?;
    let rejected = handle(pool, uid, "0", 2635, 2, &ten).await?.unwrap();
    assert_eq!(Reply::decode(rejected[0].2.as_slice())?.status, 1350);
    let snapshot = inventory(pool, uid).await?;
    let amount = |items: &[ItemDetail], id: u32| {
        items
            .iter()
            .filter_map(|d| d.main_item.as_ref())
            .find_map(|m| match &m.item {
                Some(Item::BaseItem(b)) if m.item_id == id => Some(b.num),
                _ => None,
            })
            .unwrap_or(0)
    };
    assert_eq!(amount(&snapshot, 126), 10);
    let mut tx = pool.begin().await?;
    let mut trade = settle::Trade::load(&mut tx, uid, &[101]).await?;
    trade.change(101, -i64::from(u32::MAX)).unwrap();
    trade.save(&mut tx, uid).await?;
    tx.commit().await?;
    let result = handle(pool, uid, "0", 2635, 2, &ten).await?.unwrap();
    assert_eq!(
        result.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 2636, 2634]
    );
    let got = Reply::decode(result[1].2.as_slice())?;
    assert_eq!(got.status, OK);
    assert!((1..=10).contains(&got.reward_indexes.len()));
    assert!(Notice::decode(result[2].2.as_slice())?.activities[0]
        .items
        .values()
        .all(|r| r.remain_count == 0));
    let retried = handle(pool, uid, "0", 2635, 2, &ten).await?.unwrap();
    assert_eq!(retried[0], result[1]);
    let snapshot = inventory(pool, uid).await?;
    assert_eq!(amount(&snapshot, 126), 10 - got.reward_indexes.len() as i64);
    assert_eq!(amount(&snapshot, 101), 80000);
    assert_eq!(amount(&snapshot, 401), 1);
    let history = ActivityTurntableRecordReq {
        activity_id: 7001,
        page: 2,
    }
    .encode_to_vec();
    let checked = handle(pool, uid, "0", 2637, 3, &history).await?.unwrap();
    let record = ActivityTurntableRecordRsp::decode(checked[0].2.as_slice())?;
    assert_eq!(record.records.len(), 10);
    assert_eq!(
        record.total_page,
        (imported.len() + got.reward_indexes.len()).div_ceil(10) as u32
    );
    for board in data.activities.iter().filter(|b| b.activity_id != 7001) {
        let frames = handle(
            pool,
            uid,
            "0",
            2635,
            board.activity_id,
            &req(board.activity_id, 1),
        )
        .await?
        .unwrap();
        let response = Reply::decode(frames.iter().find(|f| f.0 == 2636).unwrap().2.as_slice())?;
        assert_eq!(response.status, OK, "{}", board.activity_id);
        assert_eq!(response.reward_indexes.len(), 1);
    }
    assert_eq!(amount(&inventory(pool, uid).await?, 108), 0);
    Ok(())
}

async fn inventory_boxes(pool: &PgPool) -> Result<(), Box<dyn std::error::Error>> {
    let mut tx = pool.begin().await?;
    let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,level,main_snapshot) VALUES('box','box','box','box','a','b',37,decode('','hex')) RETURNING uid").fetch_one(&mut *tx).await?;
    seed_role(
        &mut tx,
        uid,
        &serde_json::json!({"mails":[],"items":[],"instances":[]}),
    )
    .await?;
    story_grant(
        &mut tx,
        uid,
        &[
            (6025020, 2),
            (6020990, 1),
            (6100030, 1),
            (6022010, 3),
            (6000090, 1),
        ],
        false,
    )
    .await?;
    tx.commit().await?;
    let open = |id, num, choice| {
        crate::proto::ItemUseReq {
            item_id: id,
            num,
            choose_item_id: choice,
        }
        .encode_to_vec()
    };
    let call = async |number, u: &[u8]| -> Result<crate::proto::ItemUseRsp, sqlx::Error> {
        let raw = handle(pool, uid, "0", 1959, number, u).await?.unwrap();
        decode(&raw.last().unwrap().2)
    };
    let bad = call(207, &open(6100030, 1, 101)).await?;
    assert_eq!(bad.status, 3);
    let choice = call(208, &open(6100030, 1, 102)).await?;
    assert_eq!(choice.status, OK);
    assert!(choice.items[0].main_item.as_ref().is_some_and(
        |m| m.item_id == 102 && matches!(&m.item,Some(Item::BaseItem(b))if b.num==100)
    ));
    let repeat = call(208, &open(6100030, 1, 102)).await?;
    assert_eq!(repeat, choice);
    let papers = call(209, &open(6025020, 2, 0)).await?;
    assert_eq!((papers.status, papers.items.len()), (OK, 2));
    for paper in &papers.items {
        assert!(paper
            .main_item
            .as_ref()
            .is_some_and(|m| [10090, 10010, 10100, 10240, 10350].contains(&m.item_id)
                && matches!(m.item, Some(Item::Poster(_)))));
    }
    let furniture = call(210, &open(6020990, 1, 0)).await?;
    assert_eq!(
        furniture
            .items
            .iter()
            .map(|i| i.main_item.as_ref().unwrap().item_id)
            .collect::<std::collections::BTreeSet<_>>(),
        (5043607..=5043610).collect()
    );
    let boss = call(211, &open(6022010, 3, 0)).await?;
    assert_eq!((boss.status, boss.items.len()), (OK, 3));
    for part in &boss.items {
        assert!(part.main_item.as_ref().is_some_and(
            |m| matches!(&m.item,Some(Item::Armor(a)) if a.level==37 && a.property_index==4)
        ));
    }
    let actor = call(212, &open(6000090, 1, 0)).await?;
    assert_eq!((actor.status, actor.items.len()), (OK, 1));
    let first = actor.items[0].main_item.as_ref().unwrap();
    assert!(
        first.is_new
            && matches!(&first.item,Some(Item::Character(c)) if c.level==1 && c.equipment_presets[0].weapon>0)
    );
    let mut tx = pool.begin().await?;
    let (again, _) = recruit::gift_characters(&mut tx, uid, first.item_id, 1, true)
        .await?
        .unwrap();
    assert!(!again[0].main_item.as_ref().unwrap().is_new && again[0].extras.is_empty());
    assert!(matches!(&again[0].transformed_item[0].item,Some(Item::BaseItem(b)) if b.num==3));
    tx.commit().await?;
    Ok(())
}

async fn migrated_first_character(pool: &PgPool) -> Result<(), Box<dyn std::error::Error>> {
    let mut tx = pool.begin().await?;
    let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier,main_snapshot) VALUES('old-roster','old-roster','old-roster','old-roster','a','b',decode('','hex')) RETURNING uid")
        .fetch_one(&mut *tx).await?;
    seed_role(
        &mut tx,
        uid,
        &serde_json::json!({"items":[],"instances":[],"mails":[],"characters":[],
        "got_ids":[],"instance_high":4567,"starter_rod_wear":10,"pet_capacity":123}),
    )
    .await?;
    // An unrelated object owns the old insect-net UUID, but an actual net already exists.
    let net = equipment::get()?.roll(1004001, 3999, Some(1)).unwrap();
    let poster = ItemDetail {
        main_item: Some(crate::proto::ItemInfo {
            item_id: 1,
            item_tag: 5,
            item: Some(Item::Poster(crate::proto::PosterInstance {
                poster_id: 1,
                instance_id: 1004001,
                ..Default::default()
            })),
            ..Default::default()
        }),
        ..Default::default()
    };
    for (key, payload) in [
        (3999i64, net.encode_to_vec()),
        (1004001, poster.encode_to_vec()),
    ] {
        sqlx::query(
            "INSERT INTO of_native_econ_items(uid,item_key,instance,payload) VALUES($1,$2,true,$3)",
        )
        .bind(uid)
        .bind(key)
        .bind(payload)
        .execute(&mut *tx)
        .await?;
    }
    story_grant(&mut tx, uid, &[(104, 1)], false).await?;
    sqlx::query("INSERT INTO of_native_intro(uid,step) VALUES($1,3)")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let request = crate::proto::GachaReq {
        gacha_id: 2000,
        is_single: true,
    }
    .encode_to_vec();
    let frames = recruit(pool, uid, "0", 1445, 371, &request, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(
        frames.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 1718, 1446]
    );
    let result = crate::proto::GachaRsp::decode(frames[2].2.as_slice())?;
    assert_eq!(result.status, OK);
    let detail = &result.items[0];
    let main = detail.main_item.as_ref().unwrap();
    assert!(main.is_new);
    assert!(detail.transformed_item.is_empty());
    let Some(Item::Character(actor)) = main.item.as_ref() else {
        panic!("expected native actor");
    };
    assert_eq!(
        (actor.character_id, actor.level, actor.max_level, actor.star),
        (102001, 1, 20, 0)
    );
    assert_eq!(actor.equipment_presets[0].weapon, 4568);
    assert_eq!(actor.character_skill_list.len(), 3);
    assert_eq!(
        actor.character_appearance.unwrap().insect_net_instance_id,
        3999
    );
    assert_eq!(
        actor.character_appearance.unwrap().fishing_rod_instance_id,
        1006001
    );
    let pack = PackNotice::decode(frames[0].2.as_slice())?;
    let ids: Vec<_> = pack
        .items
        .iter()
        .map(|d| d.main_item.as_ref().unwrap().item_id)
        .collect();
    assert_eq!(
        &ids[..6],
        &[1002001, 1005001, 1003001, 1001001, 1006001, 102001]
    );
    let Some(Item::Weapon(fresh)) = pack.items[6].main_item.as_ref().unwrap().item.as_ref() else {
        panic!("missing starting weapon")
    };
    assert_eq!(
        (fresh.wearer_id, fresh.instance_id, fresh.level),
        (102001, 4568, 1)
    );
    assert!(pack.items.iter().any(|d|d.main_item.as_ref().is_some_and(|m|matches!(&m.item,Some(Item::Outfit(o)) if o.dye_schemes.first().is_some_and(|s|s.is_un_lock))) && d.extra_quality==0));
    let reference = equipment::get()?.roll(1006001, 1, Some(1)).unwrap();
    let durability = |d: &ItemDetail| match &d.main_item.as_ref().unwrap().item {
        Some(Item::Weapon(w)) => w.durability,
        _ => panic!("expected rod"),
    };
    assert_eq!(
        durability(&pack.items[4]),
        durability(&reference).saturating_sub(10)
    );
    assert_eq!(sqlx::query_scalar::<_,Vec<u8>>("SELECT payload FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=1004001").bind(uid).fetch_one(pool).await?,poster.encode_to_vec());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT high FROM of_native_econ_instance_watermark WHERE uid=$1"
        )
        .bind(uid)
        .fetch_one(pool)
        .await?,
        4573
    );
    let stored = characters(pool, uid).await?;
    assert_eq!(
        stored.iter().map(|c| c.character_id).collect::<Vec<_>>(),
        [102001]
    );
    assert_eq!(stored[0].encode_to_vec(), actor.encode_to_vec());
    assert_eq!(pet_capacity(pool, uid).await?, 123);
    let replay = recruit(pool, uid, "0", 1445, 371, &request, "", "", Some(9999))
        .await?
        .unwrap();
    assert_eq!(replay, [frames[2].clone()]);
    let pet = catalog::get()?
        .items
        .iter()
        .find(|(id, v)| v.tag == 56 && pets::species(**id))
        .unwrap()
        .0
        .to_owned();
    let card = catalog::get()?
        .items
        .iter()
        .find(|(_, v)| v.tag == 57)
        .unwrap()
        .0
        .to_owned();
    let pack_pet = |key, num| MailBriefData {
        mail_id: key,
        items: vec![BaseItem { item_id: pet, num }],
        ..Default::default()
    };
    for (key, num) in [(10, 2), (11, 122)] {
        sqlx::query("INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES($1,$2,$3)")
            .bind(uid)
            .bind(i64::from(key))
            .bind(pack_pet(key, num).encode_to_vec())
            .execute(pool)
            .await?;
    }
    let armor = catalog::get()?
        .items
        .iter()
        .find_map(|(&id, t)| {
            (t.tag == 3 && equipment::get().unwrap().roll(id, 1, None).is_ok()).then_some(id)
        })
        .unwrap();
    let image = catalog::get()?
        .items
        .iter()
        .find_map(|(&id, t)| (t.tag == 5).then_some(id))
        .unwrap();
    let outfit = actor.outfit_presets[0].clothes;
    let letter = MailBriefData {
        mail_id: 1,
        items: vec![
            BaseItem {
                item_id: 1006001,
                num: 1,
            },
            BaseItem {
                item_id: armor,
                num: 1,
            },
            BaseItem {
                item_id: image,
                num: 2,
            },
            BaseItem {
                item_id: outfit,
                num: 1,
            },
        ],
        ..Default::default()
    };
    sqlx::query("INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES($1,1,$2)")
        .bind(uid)
        .bind(letter.encode_to_vec())
        .execute(pool)
        .await?;
    let claim = OperateMailsReq {
        operate_type: CLAIM,
        mail_id: 1,
    }
    .encode_to_vec();
    let raw = handle(pool, uid, "0", 1125, 372, &claim).await?.unwrap();
    let claimed = OperateMailsRsp::decode(raw[0].2.as_slice())?;
    assert_eq!((claimed.status, claimed.claim_result.len()), (OK, 5));
    assert_eq!(PackNotice::decode(raw[1].2.as_slice())?.items.len(), 4);
    for (idx, d) in claimed.claim_result[..4].iter().enumerate() {
        let m = d.main_item.as_ref().unwrap();
        let key = match m.item.as_ref().unwrap() {
            Item::Weapon(w) => w.instance_id,
            Item::Armor(a) => a.instance_id,
            Item::Poster(p) => p.instance_id,
            _ => panic!("expected native gear"),
        };
        assert_eq!(key, 4574 + idx as u32);
        assert_eq!(sqlx::query_scalar::<_,Vec<u8>>("SELECT payload FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=$2")
            .bind(uid).bind(i64::from(key)).fetch_one(pool).await?,d.encode_to_vec());
    }
    let obtain = |key| {
        OperateMailsReq {
            operate_type: CLAIM,
            mail_id: key,
        }
        .encode_to_vec()
    };
    let letters = handle(pool, uid, "0", 1125, 373, &obtain(10))
        .await?
        .unwrap();
    let receipt = OperateMailsRsp::decode(letters[0].2.as_slice())?;
    assert_eq!((receipt.status, receipt.claim_result.len()), (OK, 2));
    for d in receipt.claim_result {
        let m = d.main_item.unwrap();
        let Some(Item::Pet(p)) = m.item else {
            panic!("expected native pet")
        };
        assert!(
            m.is_new
                && p.nature_id > 0
                && p.integrity_id > 0
                && (2..=4).contains(&p.integrity.len())
        );
        assert!(
            (80..=150).contains(&p.size)
                && (100000..=300000).contains(&p.weight)
                && p.catch_time > 0
        );
    }
    let full = handle(pool, uid, "0", 1125, 374, &obtain(11))
        .await?
        .unwrap();
    assert_eq!(OperateMailsRsp::decode(full[0].2.as_slice())?.status, 1812);
    let mut tx = pool.begin().await?;
    story_grant(&mut tx, uid, &[(card, 1)], false).await?;
    tx.commit().await?;
    let ticket = crate::proto::ItemUseReq {
        item_id: card,
        num: 1,
        choose_item_id: 0,
    }
    .encode_to_vec();
    let expanded = handle(pool, uid, "0", 1959, 375, &ticket).await?.unwrap();
    assert_eq!(
        expanded.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 4538, 1960]
    );
    assert_eq!(pet_capacity(pool, uid).await?, 124);
    assert_eq!(
        handle(pool, uid, "0", 1959, 375, &ticket).await?.unwrap(),
        [expanded[2].clone()]
    );
    let freed = handle(pool, uid, "0", 1125, 376, &obtain(11))
        .await?
        .unwrap();
    assert_eq!(
        OperateMailsRsp::decode(freed[0].2.as_slice())?
            .claim_result
            .len(),
        122
    );
    let mut tx = pool.begin().await?;
    let before = super::settle::instance_high(&mut tx, uid).await?;
    assert!(code_rewards(&mut tx, uid, &[(5070001, 1), (u32::MAX, 1)])
        .await?
        .is_err());
    assert_eq!(super::settle::instance_high(&mut tx, uid).await?, before);
    let (goods, signals) = code_rewards(&mut tx, uid, &[(5070001, 2), (102001, 1), (1, 5)])
        .await?
        .unwrap();
    let maps = goods
        .iter()
        .filter_map(|d| match d.main_item.as_ref()?.item.as_ref()? {
            Item::Treasure(t) => Some(*t),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(maps.len(), 2);
    assert!(maps
        .iter()
        .all(|v| v.scene_id == 1 && v.life_gather_point_index > 0));
    assert_eq!(maps[1].instance_id, maps[0].instance_id + 1);
    assert_eq!(
        signals.iter().map(|f| f.0).collect::<Vec<_>>(),
        [1400, 1520]
    );
    assert!(
        goods[2]
            .main_item
            .as_ref()
            .is_some_and(|m| m.item_id == 102001 && !m.is_new)
            && !goods[2].transformed_item.is_empty()
    );
    tx.commit().await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM of_native_econ_recruit_log WHERE uid=$1"
        )
        .bind(uid)
        .fetch_one(pool)
        .await?,
        1
    );
    Ok(())
}
