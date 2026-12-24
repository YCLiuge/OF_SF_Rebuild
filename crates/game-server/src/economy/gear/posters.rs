use super::*;
use crate::economy::{catalog, discoveries, settle};
use pb::{RewardStatus, StatusCode};

struct GalleryState {
    owned: BTreeSet<u32>,
    discovered: BTreeSet<u32>,
    claimed: BTreeSet<u32>,
}

impl GalleryState {
    async fn load(tx: &mut Tx<'_>, uid: i64, requested: Option<u32>) -> Result<Self, sqlx::Error> {
        let (raw, saved): (Option<Vec<u8>>, Vec<i64>) = sqlx::query_as(
            "SELECT (SELECT gallery FROM of_native_panel_state WHERE uid=$1),
             ARRAY(SELECT key FROM of_native_goal_claims WHERE uid=$1
                   AND system='poster_illustration' AND ($2::bigint IS NULL OR key=$2))",
        )
        .bind(uid)
        .bind(requested.map(i64::from))
        .fetch_one(&mut **tx)
        .await?;
        let templates = equipment::get()?
            .illustrations
            .iter()
            .filter(|(id, _)| requested.is_none_or(|wanted| **id == wanted))
            .flat_map(|(_, items)| items.iter().copied())
            .map(i64::from)
            .collect();
        let mut state = Self {
            owned: discoveries::known(tx, uid, templates, false).await?,
            discovered: BTreeSet::new(),
            claimed: saved.into_iter().map(|id| id as u32).collect(),
        };
        if let Some(raw) = raw {
            let gallery: pb::PosterIllustrationListRsp = decode(&raw)?;
            for entry in gallery.poster_illustrations {
                match RewardStatus::try_from(entry.status) {
                    Ok(RewardStatus::NotReward) => {
                        state.discovered.insert(entry.poster_illustration_id);
                    }
                    Ok(RewardStatus::Reward) => {
                        state.claimed.insert(entry.poster_illustration_id);
                    }
                    _ => {}
                }
            }
        }

        Ok(state)
    }

    fn template(&self, id: u32, templates: &[u32]) -> Option<u32> {
        templates
            .iter()
            .rev()
            .copied()
            .find(|t| self.owned.contains(t))
            .or_else(|| {
                templates
                    .last()
                    .copied()
                    .filter(|_| self.discovered.contains(&id))
            })
    }

    fn entry(&self, id: u32, templates: &[u32]) -> Option<pb::PosterIllustration> {
        let status = if self.claimed.contains(&id) {
            RewardStatus::Reward
        } else if self.template(id, templates).is_some() {
            RewardStatus::NotReward
        } else {
            return None;
        };
        Some(pb::PosterIllustration {
            poster_illustration_id: id,
            status: status as i32,
        })
    }
}

pub(crate) async fn gallery(
    db: &PgPool,
    uid: i64,
) -> Result<pb::PosterIllustrationListRsp, sqlx::Error> {
    let catalog = equipment::get()?;
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let state = GalleryState::load(&mut tx, uid, None).await?;
    tx.commit().await?;
    Ok(pb::PosterIllustrationListRsp {
        status: StatusCode::Ok as i32,
        poster_illustrations: catalog
            .illustration_order
            .iter()
            .filter_map(|&id| state.entry(id, &catalog.illustrations[&id]))
            .collect(),
    })
}

pub(super) async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::PosterIllustrationRewardReq,
) -> Result<ResultFrame, sqlx::Error> {
    let id = q.poster_illustration_id;
    let fail = |code| ResultFrame::new(code, pb::PosterIllustrationRewardRsp::default());
    let Some(templates) = equipment::get()?.illustrations.get(&id) else {
        return Ok(fail(StatusCode::CfgNotFound as i32));
    };
    let state = GalleryState::load(tx, uid, Some(id)).await?;
    if state.claimed.contains(&id) {
        return Ok(fail(StatusCode::PosterIllustrationRewarded as i32));
    }
    let Some(template) = state.template(id, templates) else {
        return Ok(fail(StatusCode::PosterIllustrationNotActive as i32));
    };
    let amount = match catalog::get()?.items.get(&template).map(|t| t.quality) {
        Some(3) => 15,
        Some(4) => 20,
        _ => return Ok(fail(StatusCode::CfgNotFound as i32)),
    };
    let mut trade = settle::Trade::load(tx, uid, &[102]).await?;
    let gain = match trade.change(102, amount) {
        Ok(item) => item,
        Err(code) => return Ok(fail(code)),
    };
    sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'poster_illustration',$2)")
        .bind(uid)
        .bind(i64::from(id))
        .execute(&mut **tx)
        .await?;
    let mut result = ResultFrame::new(
        StatusCode::Ok as i32,
        pb::PosterIllustrationRewardRsp {
            items: vec![gain],
            poster_illustration: Some(pb::PosterIllustration {
                poster_illustration_id: id,
                status: RewardStatus::Reward as i32,
            }),
            ..Default::default()
        },
    );
    result.pack = Some(trade.save(tx, uid).await?);
    result.events.push(161);
    Ok(result)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(in crate::economy) use tests::gallery_claims_regression;

pub(super) async fn upgrade(
    tx: &mut Tx<'_>,
    uid: i64,
    fresh: bool,
    q: pb::PosterStarUpReq,
) -> Result<ResultFrame, sqlx::Error> {
    let fail = |code| ResultFrame::new(code, pb::PosterStarUpRsp::default());
    let key = q.poster_instance_id;
    let consume: BTreeSet<u32> = q.cost_poster_instance_id.iter().copied().collect();
    let mut keys = consume.clone();
    keys.insert(key);
    let mut bag = items(tx, uid, true, &keys).await?;
    let Some(mut target) = bag.remove(&key) else {
        return Ok(fail(3));
    };
    let Some(Item::Poster(poster)) = target.main_item.as_mut().and_then(|m| m.item.as_mut()) else {
        return Ok(fail(3));
    };
    let Some(stars) = equipment::get()?
        .poster_stars
        .get(&poster.poster_id)
        .filter(|s| s.contains(&poster.star))
    else {
        return Ok(fail(12));
    };
    let max = *stars.last().expect("nonempty star table");
    if poster.star == max {
        return Ok(fail(380));
    }
    if consume.is_empty()
        || consume.contains(&key)
        || consume.len() != q.cost_poster_instance_id.len()
    {
        return Ok(fail(3));
    }
    let actors = roster(tx, uid, fresh).await?;
    let assigned: BTreeSet<_> = actors
        .values()
        .flat_map(|c| &c.equipment_presets)
        .flat_map(|p| &p.posters)
        .map(|s| s.poster_id)
        .collect();
    let mut total = poster.star;
    for id in &consume {
        let Some((Item::Poster(material), _, _)) = bag.get(id).and_then(kind) else {
            return Ok(fail(3));
        };
        if material.poster_id != poster.poster_id
            || material.wearer_id != 0
            || assigned.contains(id)
            || !stars.contains(&material.star)
        {
            return Ok(fail(3));
        }
        total = total.saturating_add(material.star).min(max);
    }
    poster.star = total;
    let mut character: Vec<_> = actors
        .into_values()
        .filter(|c| {
            c.character_id == poster.wearer_id
                || c.equipment_presets
                    .iter()
                    .flat_map(|p| &p.posters)
                    .any(|s| s.poster_id == key)
        })
        .collect();
    let refs = poster_compat::referenced(character.iter()).collect();
    let worn = items(tx, uid, true, &refs).await?;
    poster_compat::mask(&mut character, &poster_compat::omitted(worn.values()));
    let ids: Vec<_> = consume.into_iter().map(i64::from).collect();
    sqlx::query("WITH removed AS (DELETE FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key=ANY($2))
        INSERT INTO of_native_econ_removed(uid,instance,item_key) SELECT $1,true,unnest($2::bigint[]) ON CONFLICT DO NOTHING")
        .bind(uid).bind(ids).execute(&mut **tx).await?;
    save_item(tx, uid, key, true, &target).await?;
    let mut result = ResultFrame::new(
        1,
        pb::PosterStarUpRsp {
            poster_instance_id: key,
            cost_poster_instance_id: q.cost_poster_instance_id,
            star: total,
            character,
            ..Default::default()
        },
    );
    result.change = Change::Instances([key].into());
    result.pack = Some(pb::PackNotice {
        status: 1,
        items: vec![target],
        ..Default::default()
    });
    result.events.push(160);
    Ok(result)
}
