use super::*;
use crate::economy::life::crafts::set_count;

pub(in crate::economy) async fn pictorial_regression(db: &PgPool) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO of_native_players(slot,username,name,name_key,salt,verifier)
         VALUES('life-atlas','life-atlas','life-atlas','life-atlas','a','b') RETURNING uid",
    )
    .fetch_one(&mut *tx)
    .await?;
    crate::economy::enroll_starter(&mut tx, uid).await?;
    let cfg = get()?;
    for (kind, item, achievement) in [
        (1, 5012001, 150120011),
        (2, 5022001, 150220011),
        (3, 5041001, 150410011),
        (4, 5052001, 150520011),
        (5, 5032001, 150320011),
        (6, 20200001, 122000011),
    ] {
        let career = &cfg.careers[&kind];
        let goal = num(&cfg.goals[&achievement], "count_param", 1);
        set_count(&mut tx, uid, achievement, goal).await?;
        assert_eq!(
            pictorial_counts(&mut tx, uid, kind, career).await?[&item],
            u64::from(goal)
        );
        assert_eq!(add_book(&mut tx, uid, kind, item, 2).await?, goal + 2);
        sqlx::query("DELETE FROM of_native_econ_achievements WHERE uid=$1 AND achievement=$2")
            .bind(uid)
            .bind(i64::from(achievement))
            .execute(&mut *tx)
            .await?;
        let progress = achievements(&mut tx, uid, kind, career, 86400).await?;
        assert!(progress
            .life_achieve
            .iter()
            .any(|a| a.achieve_id == achievement && a.count >= u64::from(goal)));
        let req = pb::GetLifeAchievementRewardReq {
            life_type: kind,
            achieve_id: achievement,
        };
        let mut out = Vec::new();
        let (status, raw) = claim(&mut tx, uid, req, &mut out).await?;
        assert_eq!(status, OK, "profession {kind}");
        let reply: pb::GetLifeAchievementRewardRsp = decode(&raw)?;
        assert_eq!(reply.rewarded_achieve_ids, [achievement]);
        assert!(!reply.items.is_empty());
        assert_eq!(claim(&mut tx, uid, req, &mut out).await?.0, 207);
    }
    // Cumulative totals include a previous achievement-only save. A duplicated
    // material in a single gather advances every tier once, in catalog order.
    let item = 20200001;
    let prior = book(&mut tx, uid, 6).await?[&item];
    let updates = gather_progress(&mut tx, uid, &[(item, 2), (item, 3)]).await?;
    assert_eq!(book(&mut tx, uid, 6).await?[&item], prior + 5);
    let career = &cfg.careers[&6];
    let goals = list(&career.recipes[&item], career.recipe_tasks);
    assert_eq!(updates.len(), goals.len());
    for (notice, goal) in updates.iter().zip(goals) {
        let id = num(goal, "achieve_condition_i_d", 0);
        assert_eq!(notice.achieve_id, id);
        assert_eq!(
            notice.count,
            (prior + 5).min(u64::from(num(&cfg.goals[&id], "count_param", 0)))
        );
    }
    tx.commit().await?;
    Ok(())
}
