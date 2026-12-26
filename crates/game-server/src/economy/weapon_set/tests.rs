use super::*;
use crate::{economy, proto as pb, proto::item_info::Item};
use sqlx::{postgres::PgConnectOptions, PgPool};
use std::{collections::BTreeSet, path::PathBuf};

#[test]
fn reviewed_templates_are_unique_and_ordered() {
    assert_eq!(ids().len(), 444);
    assert!(ids().windows(2).all(|pair| pair[0] < pair[1]));
    // Axes use weapon type zero. Same names at different qualities are distinct.
    for id in [1101100, 1101101, 1101501, 1202101, 1302208, 1302508] {
        assert!(ids().contains(&id));
    }
    for id in [101, 220, 1000001, 1101309, 1201100, 1302108, 1403110] {
        assert!(!ids().contains(&id));
    }
}

fn weapon(item: &ItemDetail) -> &pb::WeaponInstance {
    match &item.main_item.as_ref().unwrap().item {
        Some(Item::Weapon(w)) => w,
        _ => panic!("non-weapon in weapon reward"),
    }
}

async fn page(
    pool: &PgPool,
    uid: i64,
    system: i32,
    start: u32,
    end: u32,
) -> anyhow::Result<pb::GetWeaponRsp> {
    let request = pb::GetWeaponReq {
        weapon_system_type: system,
        start_index: start,
        end_index: end,
    };
    let frames = economy::pages::read(pool, uid, 1401, 7, &request.encode_to_vec()).await?;
    assert_eq!((frames.len(), frames[0].0, frames[0].1), (1, 1402, 7));
    assert!(frames[0].2.len() <= MAX_BODY);
    let reply = pb::GetWeaponRsp::decode(frames[0].2.as_slice())?;
    assert_eq!(reply.status, 1);
    Ok(reply)
}

async fn locked(pool: &PgPool, uid: i64) -> Result<Tx<'static>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 FOR UPDATE")
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
    Ok(tx)
}

// Run in its own test process against a newly created, empty local database.
// Never take the game's connection URL or the default PostgreSQL port.
#[tokio::test]
#[ignore = "Needs isolated_weapon_set, OFSF_WEAPON_TEST_PORT / PASSWORD and OFSF_RESOURCES"]
async fn native_weapon_set() -> anyhow::Result<()> {
    let port: u16 = std::env::var("OFSF_WEAPON_TEST_PORT")?.parse()?;
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username("weapon_regression")
        .password(&std::env::var("OFSF_WEAPON_TEST_PASSWORD")?)
        .database("isolated_weapon_set");
    let resources = PathBuf::from(std::env::var_os("OFSF_RESOURCES").unwrap());
    let pool = PgPool::connect_with(options.clone()).await?;
    let empty: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM pg_tables WHERE schemaname='public')")
            .fetch_one(&pool)
            .await?;
    anyhow::ensure!(empty, "requires a new, empty test database");
    let _runtime = crate::runtime::Runtime::open(pool.clone(), &resources).await?;
    let items = catalog::get()?;
    let gear = equipment::get()?;
    let released = shop::released_equipment()?;
    let actual: Vec<_> = released
        .iter()
        .copied()
        .filter(|&id| eligible(items, gear, id))
        .collect();
    assert_eq!(actual, ids());
    assert!(released.contains(&1302108) && !gear.playable_weapon(1302108));

    // Keep a pre-existing, equipped, locked and strengthened copy of a reward.
    let mut tx = pool.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('weapon','weapon','weapon','weapon','a','b') RETURNING uid",
    )
    .fetch_one(&mut *tx)
    .await?;
    economy::enroll_starter(&mut tx, uid).await?;
    let mut bag = Trade::load(&mut tx, uid, &[]).await?;
    let mut old = bag.grant(1101101, Some(10)).unwrap();
    bag.save(&mut tx, uid).await?;
    let Some(Item::Weapon(w)) = old.main_item.as_mut().unwrap().item.as_mut() else {
        unreachable!()
    };
    w.is_lock = true;
    w.strength_level = 3;
    w.strength_exp = 7;
    w.wearer_id = 101001;
    let actor = pb::Character {
        character_id: w.wearer_id,
        equipment_presets: vec![pb::EquipmentPreset {
            weapon: w.instance_id,
            ..Default::default()
        }],
        ..Default::default()
    };
    sqlx::query(
        "UPDATE of_native_econ_items SET payload=$3 WHERE uid=$1 AND instance AND item_key=$2",
    )
    .bind(uid)
    .bind(i64::from(w.instance_id))
    .bind(old.encode_to_vec())
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3)")
        .bind(uid)
        .bind(i64::from(actor.character_id))
        .bind(actor.encode_to_vec())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let before = economy::inventory(&pool, uid).await?;
    assert!(before.contains(&old));
    let previous = page(&pool, uid, 0, 0, 0).await?.total_num;

    // Fail on the very last ID, then exercise a corrupt signed watermark.
    for high in [i64::from(u32::MAX) - ids().len() as i64 + 1, i64::MAX] {
        let mut tx = locked(&pool, uid).await?;
        sqlx::query("UPDATE of_native_econ_instance_watermark SET high=$2 WHERE uid=$1")
            .bind(uid)
            .bind(high)
            .execute(&mut *tx)
            .await?;
        assert!(matches!(grant(&mut tx, uid).await?, Err(1350)));
        assert_eq!(economy::settle::instance_high(&mut tx, uid).await?, high);
        tx.rollback().await?;
        assert_eq!(economy::inventory(&pool, uid).await?, before);
    }

    // Force the last write to fail after inventory and discovery rows were
    // inserted. Commit the outer transaction to prove the savepoint works.
    let mut tx = locked(&pool, uid).await?;
    sqlx::query("ALTER TABLE of_native_econ_instance_watermark ADD CONSTRAINT fail_set CHECK (false) NOT VALID")
        .execute(&mut *tx).await?;
    let error = grant(&mut tx, uid).await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().constraint(),
        Some("fail_set")
    );
    sqlx::query("ALTER TABLE of_native_econ_instance_watermark DROP CONSTRAINT fail_set")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    assert_eq!(economy::inventory(&pool, uid).await?, before);
    let owned: Vec<i64> =
        sqlx::query_scalar("SELECT item FROM of_native_econ_owned WHERE uid=$1 ORDER BY item")
            .bind(uid)
            .fetch_all(&pool)
            .await?;
    assert_eq!(owned, [1101101]);

    let mut tx = locked(&pool, uid).await?;
    assert!(grant(&mut tx, uid).await?.is_ok());
    tx.rollback().await?;
    assert_eq!(economy::inventory(&pool, uid).await?, before);
    let mut tx = locked(&pool, uid).await?;
    // Cross a reserved starter ID while allocating this set.
    sqlx::query("UPDATE of_native_econ_instance_watermark SET high=1000999 WHERE uid=$1")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    let (awards, frames) = grant(&mut tx, uid).await?.unwrap();
    tx.commit().await?;
    assert_eq!(awards.len(), ids().len());
    let mut quality = [0; 5];
    let mut system = [0; 5];
    let mut keys = BTreeSet::new();
    for (item, &id) in awards.iter().zip(ids()) {
        let info = item.main_item.as_ref().unwrap();
        let w = weapon(item);
        assert_eq!(
            (info.item_tag, info.item_id, w.weapon_id, item.pack_type),
            (2, id, id, 0)
        );
        assert_eq!(item.extra_quality, items.items[&id].quality);
        quality[item.extra_quality as usize] += 1;
        system[items.equipment_systems[&(1401, id)] as usize] += 1;
        assert!(w.instance_id > 1000999 && w.instance_id != 1001001 && keys.insert(w.instance_id));
        assert!(w.level > 0 && w.property_index > 0 && w.star == 1 && !w.is_lock);
        assert_eq!((w.wearer_id, w.strength_level, w.strength_exp), (0, 0, 0));
    }
    assert_eq!(quality, [96, 87, 87, 87, 87]);
    assert_eq!(system, [0, 139, 86, 86, 133]);
    assert_eq!(frames.len(), 2);
    let mut notices = Vec::new();
    for ((kind, packet, bytes), count) in frames.iter().zip([256, 188]) {
        assert_eq!((*kind, *packet), (1400, 0));
        assert!(bytes.len() <= MAX_BODY);
        let notice = pb::PackNotice::decode(bytes.as_slice())?;
        assert_eq!((notice.status, notice.items.len()), (1, count));
        notices.extend(notice.items);
    }
    assert_eq!(notices, awards);
    let receipt = pb::UseRedemptionCodeRsp {
        status: 1,
        code: "A".repeat(48),
        rewards: awards.clone(),
    };
    assert!(receipt.encoded_len() <= MAX_BODY);
    assert_eq!(
        pb::UseRedemptionCodeRsp::decode(receipt.encode_to_vec().as_slice())?,
        receipt
    );
    eprintln!(
        "444 weapons: {} + {} notice bytes, {} receipt bytes",
        frames[0].2.len(),
        frames[1].2.len(),
        receipt.encoded_len()
    );

    // New connections must load both the cached starter overlay and the
    // native paged weapon API from committed data.
    let fresh = PgPool::connect_with(options).await?;
    let after = economy::inventory(&fresh, uid).await?;
    assert_eq!(after.len(), before.len() + awards.len());
    assert!(before
        .iter()
        .chain(&awards)
        .all(|detail| after.contains(detail)));
    let saved: Vec<u8> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=$2",
    )
    .bind(uid)
    .bind(i64::from(actor.character_id))
    .fetch_one(&fresh)
    .await?;
    assert_eq!(actor.encode_to_vec(), saved);
    let all = page(&fresh, uid, 0, 0, 0).await?;
    assert_eq!(all.total_num, previous + ids().len() as u32);
    assert_eq!(all.end_index, all.total_num);
    let mut paged = vec![];
    while paged.len() < all.weapons.len() {
        let index = paged.len() as u32;
        let next = page(&fresh, uid, 0, index, index + 64).await?;
        assert!(next.end_index > index && next.end_index <= index + 64);
        paged.extend(next.weapons);
    }
    assert_eq!(paged, all.weapons);
    for i in 1..=4 {
        let filtered = page(&fresh, uid, i, 0, 0).await?;
        assert_eq!(
            filtered
                .weapons
                .iter()
                .filter(|w| keys.contains(&w.instance_id))
                .count(),
            system[i as usize]
        );
    }
    let mut tx = locked(&fresh, uid).await?;
    assert_eq!(
        economy::settle::instance_high(&mut tx, uid).await?,
        i64::from(*keys.last().unwrap())
    );
    assert_eq!(
        economy::settle::owned(&mut tx, uid)
            .await?
            .intersection(&ids().iter().copied().collect())
            .count(),
        ids().len()
    );
    tx.rollback().await?;
    Ok(())
}
