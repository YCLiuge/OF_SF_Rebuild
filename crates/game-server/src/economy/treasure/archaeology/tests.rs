use super::*;

pub(in crate::economy) async fn illustration_regression(db: &sqlx::PgPool) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('archaeology','archaeology','archaeology','archaeology','a','b') RETURNING uid",
    )
    .fetch_one(&mut *tx)
    .await?;
    crate::economy::enroll_starter(&mut tx, uid).await?;
    sqlx::query(
        "INSERT INTO of_native_world_receipts VALUES($1,'treasure_illustration','0:5090001')",
    )
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO of_native_econ_owned VALUES($1,5090002),($1,5090003)")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    let shown = info(&mut tx, uid).await?;
    assert_eq!(shown.book_reward, [1]);
    let kind = pb::EArchaeologyType::Book as i32;
    let achieve_id = 150000501;
    assert!(shown
        .achieves
        .iter()
        .any(|category| category.achieve_type == kind
            && category
                .treasure_achieve
                .iter()
                .any(|a| a.achieve_id == achieve_id && a.count == 2)));
    let mut frames = vec![];
    assert_eq!(
        claim(
            &mut tx,
            uid,
            pb::TreasureIllustrationRewardReq {
                archaeology_type: kind,
                id: 1
            },
            &mut pb::TreasureIllustrationRewardRsp::default(),
            &mut frames
        )
        .await?,
        207
    );
    let mut result = pb::GetTreasureAchieveRewardRsp::default();
    let request = pb::GetTreasureAchieveRewardReq {
        archaeology_type: kind,
        achieve_id,
    };
    assert_eq!(
        milestone(&mut tx, uid, request, &mut result, &mut frames).await?,
        1
    );
    assert!(!result.items.is_empty());
    assert_eq!(
        milestone(&mut tx, uid, request, &mut result, &mut frames).await?,
        207
    );
    tx.commit().await?;
    Ok(())
}
