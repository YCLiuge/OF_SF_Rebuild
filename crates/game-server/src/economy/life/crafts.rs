use super::*;
mod progress;
pub(super) mod recipe;
mod settlement;
use crate::economy::{catalog as items, prayer, shop};
pub(super) use progress::studied;
pub(crate) use progress::food_eaten;
use rand::{rngs::OsRng, Rng};
use recipe::{Activity, Bonus};

use super::pictorial::{achievements, add_book, book_item, claim, counts, pictorial_counts};

pub(super) async fn panel(
    tx: &mut Tx<'_>,
    uid: i64,
    q: &Packet,
    stamp: i64,
    out: &mut Frames,
) -> Result<Reply, sqlx::Error> {
    if q.msg_id == 1387 {
        return claim(tx, uid, decode(&q.body)?, out).await;
    }
    let kind = decode::<pb::GetLifeInfoReq>(&q.body)?.life_type;
    let career = get()?.careers.get(&kind);
    Ok(match q.msg_id {
        1365 => {
            let mut r = pb::GetOneTypeLifePictorialBookCountRsp::default();
            let Some(career) = career else {
                return Ok(rsp!(r, 3));
            };
            r.life_achieve_count_lst = pictorial_counts(tx, uid, kind, career)
                .await?
                .into_iter()
                .map(|(id, count)| pb::LifeAchieveCount { id, count })
                .collect();
            rsp!(r, OK)
        }
        1369 => {
            let mut r = pb::GetLifeInfoRsp::default();
            let Some(c) = career else {
                return Ok(rsp!(r, 3));
            };
            let life = base(tx, uid, kind).await?;
            if life.level == 0 {
                return Ok(rsp!(r, 3));
            }
            r.life_base_info = Some(life);
            r.life_skill = Some(pb::LifeSkill {
                life_type: kind,
                life_skill_info: skills::entries(tx, uid, kind, c).await?,
            });
            r.life_achieve = Some(achievements(tx, uid, kind, c, stamp).await?);
            rsp!(r, OK)
        }
        1391 => {
            let mut r = pb::GetLifeAchieveRsp::default();
            let Some(c) = career else {
                return Ok(rsp!(r, 30));
            };
            r.life_achieve = Some(achievements(tx, uid, kind, c, stamp).await?);
            rsp!(r, OK)
        }
        1389 => {
            let mut r = pb::LifeLeveUpRsp::default();
            let Some(c) = career else {
                return Ok(rsp!(r, 3));
            };
            let mut b = base(tx, uid, kind).await?;
            let Some(t) = c.levels.get(&b.level) else {
                return Ok(rsp!(r, 12));
            };
            r.life_base_info = Some(b);
            if !c.levels.contains_key(&(b.level + 1)) {
                return Ok(rsp!(r, 1378));
            }
            let xp = num(t, "upgrade_level_by_proficiency", 0);
            if b.proficiency_value < xp {
                return Ok(rsp!(r, 1376));
            }
            let pre = if kind == 2 {
                "up_level_need_item"
            } else {
                "need_item"
            };
            let id = num(t, &format!("{pre}_i_d"), 0);
            let mut pay_trade = Trade::load(tx, uid, &[id.into()]).await?;
            if let Err(s) = pay(
                &mut pay_trade,
                &[(id, i64::from(num(t, &format!("{pre}_count"), 0)))],
            ) {
                return Ok(rsp!(r, s));
            }
            b.level += 1;
            b.proficiency_value -= xp;
            save_base(tx, uid, &b).await?;
            r.life_base_info = Some(b);
            out.push((1400, 0, pay_trade.save(tx, uid).await?.encode_to_vec()));
            rsp!(r, OK)
        }
        _ => return Err(invalid("unknown profession panel")),
    })
}
pub(super) async fn set_count(
    tx: &mut Tx<'_>,
    uid: i64,
    aid: u32,
    total: u32,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO of_native_econ_achievements VALUES($1,$2,$3) ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count").bind(uid).bind(i64::from(aid)).bind(i64::from(total)).execute(&mut **tx).await?;
    Ok(())
}
pub(super) async fn gain_proficiency(
    tx: &mut Tx<'_>,
    uid: i64,
    b: &mut pb::LifeBaseInfo,
    gain: u32,
    out: &mut Frames,
) -> Result<(), sqlx::Error> {
    if gain > 0 {
        b.proficiency_value = b.proficiency_value.saturating_add(gain);
        save_base(tx, uid, b).await?;
        out.push((
            1368,
            0,
            pb::LifeProficiencyNotice {
                status: OK,
                life_proficiency: Some(pb::LifeProficiency {
                    life_type: b.life_type,
                    proficiency_value: b.proficiency_value,
                }),
            }
            .encode_to_vec(),
        ));
    }
    Ok(())
}
pub(super) async fn produce(
    tx: &mut Tx<'_>,
    uid: i64,
    q: &Packet,
    stamp: i64,
    out: &mut Frames,
) -> Result<Reply, sqlx::Error> {
    let (kind, id, fire) = match q.msg_id {
        1379 => {
            let v: pb::CookingFoodReq = decode(&q.body)?;
            (1, v.food_id, v.has_camp_fire)
        }
        1381 => (3, decode::<pb::MakePropReq>(&q.body)?.make_id, false),
        1383 => (
            4,
            decode::<pb::HandicraftReq>(&q.body)?.handicraft_id,
            false,
        ),
        1385 => (5, decode::<pb::SewingReq>(&q.body)?.sewing_id, false),
        _ => return Err(invalid("unknown crafting message")),
    };
    let mut r = pb::CookingFoodRsp::default();
    let c = &get()?.careers[&kind];
    let Some(row) = c.recipes.get(&id) else {
        return Ok(rsp!(r, 12));
    };
    let Some(plan) = c.plans.get(&id) else {
        return Ok(rsp!(r, 12));
    };
    let cooking = plan.activity == Activity::Cook;
    if plan.activity == Activity::Weave && row["is_show"] != true {
        return Ok(rsp!(r, 30));
    }
    if !cooking {
        let opens = row["opening_time"].as_str().filter(|s| !s.is_empty());
        let closes = row["closing_time"].as_str().filter(|s| !s.is_empty());
        if opens.is_some() || closes.is_some() {
            let now = shop::calendar::format(stamp + 28800);
            if opens.is_some_and(|s| s > now.as_str()) || closes.is_some_and(|s| s < now.as_str()) {
                return Ok(rsp!(r, 30));
            }
        }
    }
    let mut life = base(tx, uid, kind).await?;
    if cooking && life.level == 0 {
        life.level = 1
    }
    if life.level < plan.level {
        return Ok(rsp!(r, 251));
    }
    let mut trade = Trade::load(tx, uid, &plan.keys).await?;
    let bonus = Bonus::from_skills(plan.activity, skills::learned(tx, uid, kind).await?);
    let bill = match settlement::settle(&mut trade, kind, plan, &bonus, &mut OsRng) {
        Ok(v) => v,
        Err(status) => return Ok(rsp!(r, status)),
    };
    let mut pack = trade.save(tx, uid).await?;
    order(&mut pack, &bill.order);
    if cooking {
        out.push((1400, 0, pack.encode_to_vec()));
    }
    if bill.result.is_success {
        if !cooking {
            progress::dispatch(tx, uid, plan.activity.event(), out).await?;
        }
        let action = progress::Action::Crafted {
            activity: plan.activity,
            row,
            item: bill.product,
            fire,
        };
        progress::note(tx, uid, &mut life, action, stamp, out).await?;
        if cooking {
            progress::dispatch(tx, uid, plan.activity.event(), out).await?;
            if let Some(p) = crate::network::current_peer(uid as u32) {
                crate::story::directory::fact(tx, &p, 168, None, out)
                    .await
                    .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
            }
        }
    } else if cooking {
        progress::note(tx, uid, &mut life, progress::Action::BurntDish, stamp, out).await?;
    }
    if !cooking {
        out.push((1400, 0, pack.encode_to_vec()));
    }
    r.life_common_result = Some(bill.result);
    Ok(rsp!(r, OK))
}
