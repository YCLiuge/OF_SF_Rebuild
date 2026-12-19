use super::*;

pub(in crate::economy) async fn gallery_claims_regression(db: &PgPool) -> anyhow::Result<()> {
    let visible = &equipment::get()?.illustration_order;
    let cfg = catalog::get()?;
    let gallery_ids: Vec<_> = visible
        .iter()
        .copied()
        .filter(|id| cfg.items.get(id).is_some_and(|item| item.quality == 3))
        .take(5)
        .collect();
    let [in_bag, imported, already_claimed, locked, drawn] = gallery_ids.as_slice() else {
        anyhow::bail!("test requires five visible quality-3 posters");
    };
    let in_bag = *in_bag;
    let imported = *imported;
    let already_claimed = *already_claimed;
    let locked = *locked;
    let drawn = *drawn;
    let mut tx = db.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('gallery','gallery','gallery','gallery','a','b') RETURNING uid",
    )
    .fetch_one(&mut *tx)
    .await?;
    crate::economy::enroll_starter(&mut tx, uid).await?;
    let instance = 999_999;
    let poster = pb::ItemDetail {
        main_item: Some(pb::ItemInfo {
            item_id: in_bag,
            item_tag: pb::EBagItemTag::Poster as i32,
            item: Some(Item::Poster(pb::PosterInstance {
                poster_id: in_bag,
                instance_id: instance,
                star: 1,
                ..Default::default()
            })),
            ..Default::default()
        }),
        ..Default::default()
    };
    save_item(&mut tx, uid, instance, true, &poster).await?;
    let snapshot = pb::PosterIllustrationListRsp {
        status: StatusCode::Ok as i32,
        poster_illustrations: vec![
            pb::PosterIllustration {
                poster_illustration_id: imported,
                status: RewardStatus::NotReward as i32,
            },
            pb::PosterIllustration {
                poster_illustration_id: already_claimed,
                status: RewardStatus::Reward as i32,
            },
        ],
    };
    sqlx::query(
        "INSERT INTO of_native_panel_state(uid,abilities,gallery,tiers,wishes,wish_week,week_sent)
                 VALUES($1,''::bytea,$2,''::bytea,''::bytea,'',0)",
    )
    .bind(uid)
    .bind(snapshot.encode_to_vec())
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO of_native_econ_recruit_log(uid,pool,seq,item,at) VALUES($1,2002,1,$2,0)",
    )
    .bind(uid)
    .bind(i64::from(drawn))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let epoch = sqlx::query_scalar("SELECT epoch FROM of_native_players WHERE uid=$1")
        .bind(uid)
        .fetch_one(db)
        .await?;
    let bag = crate::economy::inventory(db, uid).await?;
    tokio::try_join!(
        crate::economy::repair_discoveries(db, uid, epoch, &bag),
        crate::economy::repair_discoveries(db, uid, epoch, &bag),
    )?;
    sqlx::query("DELETE FROM of_native_econ_recruit_log WHERE uid=$1")
        .bind(uid)
        .execute(db)
        .await?;
    // Discovery must survive disassembly. Opening a panel should never rescan instances.
    sqlx::query("DELETE FROM of_native_econ_items WHERE uid=$1 AND instance")
        .bind(uid)
        .execute(db)
        .await?;
    assert_eq!(
        gallery(db, uid).await?.poster_illustrations,
        [
            pb::PosterIllustration {
                poster_illustration_id: in_bag,
                status: RewardStatus::NotReward as i32
            },
            pb::PosterIllustration {
                poster_illustration_id: imported,
                status: RewardStatus::NotReward as i32
            },
            pb::PosterIllustration {
                poster_illustration_id: already_claimed,
                status: RewardStatus::Reward as i32
            },
            pb::PosterIllustration {
                poster_illustration_id: drawn,
                status: RewardStatus::NotReward as i32
            },
        ]
    );
    let mut tx = db.begin().await?;
    let balance = settle::Trade::load(&mut tx, uid, &[102])
        .await?
        .balance(102);
    for (id, status) in [
        (in_bag, StatusCode::Ok),
        (imported, StatusCode::Ok),
        (already_claimed, StatusCode::PosterIllustrationRewarded),
        (imported, StatusCode::PosterIllustrationRewarded),
        (drawn, StatusCode::Ok),
        (locked, StatusCode::PosterIllustrationNotActive),
    ] {
        let result = claim(
            &mut tx,
            uid,
            pb::PosterIllustrationRewardReq {
                poster_illustration_id: id,
            },
        )
        .await?;
        assert_eq!(result.status, status as i32);
    }
    assert_eq!(
        settle::Trade::load(&mut tx, uid, &[102])
            .await?
            .balance(102),
        balance + 45
    );
    tx.commit().await?;
    let entries = gallery(db, uid).await?.poster_illustrations;
    assert_eq!(entries.len(), 4);
    assert!(entries
        .iter()
        .all(|entry| entry.status == RewardStatus::Reward as i32));
    Ok(())
}
