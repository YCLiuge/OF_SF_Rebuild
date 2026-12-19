//! Native timed food and global effects. SQL effects and inventory share the player's transaction.
use super::*;
use crate::economy::{
    operation_session,
    payments::{Receipt, Trade},
};
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};
type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;
const FOOD: i32 = 2;
const GLOBAL: i32 = 1;
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
type States = BTreeMap<(i32, u32), i64>;
pub(super) struct Catalog {
    accepted: BTreeSet<u32>,
    rules: BTreeMap<u32, (i32, u32, i64)>,
    families: BTreeMap<u32, u32>,
}
impl Catalog {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let read = |file: &str, key: &str| -> Result<Vec<serde_json::Value>> {
            let v: serde_json::Value = serde_json::from_slice(&std::fs::read(
                root.join("data").join(format!("{file}.json")),
            )?)?;
            v[key]["datas"]
                .as_array()
                .cloned()
                .context("consumable table missing")
        };
        let mut s = Self {
            accepted: BTreeSet::new(),
            rules: BTreeMap::new(),
            families: BTreeMap::new(),
        };
        for r in read("Item", "item")? {
            if matches!(r["new_bag_item_tag"].as_u64(), Some(10 | 29)) {
                s.accepted
                    .insert(r["i_d"].as_u64().context("consumable item id")? as u32);
            }
        }
        for r in read("Cooking", "cook_affect")? {
            let id = r["i_d"].as_u64().context("food item id")? as u32;
            let key = r["buff_i_d"].as_u64().context("food buff id")? as u32;
            s.rules.insert(
                id,
                (
                    FOOD,
                    key,
                    r["food_effect_type_param"]
                        .as_i64()
                        .context("food duration")?,
                ),
            );
            s.families.insert(
                key,
                r["new_cook_food_affect_type"].as_u64().unwrap_or(0) as u32,
            );
        }
        for base in [481, 491] {
            for (n, d) in [1, 3, 7, 30, 15].into_iter().enumerate() {
                s.rules.insert(base + n as u32, (GLOBAL, base, 86400 * d));
            }
        }
        s.rules.insert(471, (GLOBAL, 471, 600));
        Ok(s)
    }
}
fn groups(state: &States) -> Vec<pb::PlayerBuff> {
    [FOOD, GLOBAL]
        .into_iter()
        .map(|system_type| pb::PlayerBuff {
            system_type,
            buff_lst: state
                .iter()
                .filter(|((s, _), _)| *s == system_type)
                .map(|((_, id), end)| pb::Buff {
                    buff_id: *id,
                    end_time: *end,
                })
                .collect(),
        })
        .collect()
}
pub(super) fn fill_actor(a: &mut pb::ScenePlayer, g: &[pb::PlayerBuff]) {
    for (sys, field) in [
        (FOOD, &mut a.food_buff_ids),
        (GLOBAL, &mut a.global_buff_ids),
    ] {
        *field = g
            .iter()
            .filter(|b| b.system_type == sys)
            .flat_map(|v| v.buff_lst.iter().map(|e| e.buff_id))
            .collect();
    }
}
async fn states(tx: &mut Tx<'_>, uid: i64) -> Result<States> {
    let rows: Vec<(i32, i64, i64)> =
        sqlx::query_as("SELECT system,effect,ends FROM of_native_consumable_effects WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(s, k, e)| ((s, k as u32), e))
        .collect())
}
fn deadline(peer: &Peer, s: &States) {
    peer.consumable_deadline
        .store(s.values().min().copied().unwrap_or(0), Ordering::Release);
}
enum Event {
    Owner(u32, Vec<u8>),
    Scene(i32, Vec<u32>, bool),
    Wardrobe(Vec<(u32, pb::SceneCharacterOutfitPreset)>),
}
fn deliver(scene: &Scene, p: &Peer, out: Vec<Event>) -> Result<()> {
    for event in out {
        match event {
            Event::Owner(id, v) => p.send(id, 0, v.into())?,
            Event::Scene(k, ids, add) => {
                if scene.location(p).is_some() {
                    scene.consumable_change(p, k, &ids, add)?;
                }
            }
            Event::Wardrobe(looks) => {
                if scene.location(p).is_some() {
                    scene.publish_dyes(p, &looks)?;
                }
            }
        }
    }
    Ok(())
}
impl Profiles {
    async fn remove_expired(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        s: &mut States,
        stamp: i64,
        notify: bool,
    ) -> Result<Vec<Event>> {
        if s.values().all(|end|*end>stamp){return Ok(Vec::new());}
        let mut out = vec![];
        let mut removed = vec![];
        let mut costume = vec![];
        for kind in [FOOD, GLOBAL] {
            let expired: Vec<_> = s
                .iter()
                .filter_map(|(&(k, id), &end)| (k == kind && end <= stamp).then_some(id))
                .collect();
            if expired.is_empty() {
                continue;
            }
            for id in &expired {
                s.remove(&(kind, *id));
            }
            if kind == GLOBAL {
                costume = expired.clone();
            }
            if notify {
                removed.push(pb::PlayerBuff {
                    system_type: kind,
                    buff_lst: expired
                        .iter()
                        .map(|id| pb::Buff {
                            buff_id: *id,
                            end_time: 0,
                        })
                        .collect(),
                });
                out.push(Event::Scene(kind, expired, false));
            }
        }
        sqlx::query("DELETE FROM of_native_consumable_effects WHERE uid=$1 AND ends<=$2")
            .bind(uid)
            .bind(stamp)
            .execute(&mut **tx)
            .await?;
        if !removed.is_empty() {
            out.push(Event::Owner(
                1880,
                pb::PlayerBuffNotice {
                    status: 1,
                    player_buffs: removed,
                }
                .encode_to_vec(),
            ));
        }
        if costume.iter().any(|v| matches!(v, 481 | 491)) {
            let changed = self.dress.remove_expired(tx, uid, &costume).await?;
            if notify && !changed.is_empty() {
                let mut looks = vec![];
                for c in &changed {
                    let main = pb::PlayerMainDataRsp {
                        team: Some(pb::Team {
                            char1: c.character_id,
                            ..Default::default()
                        }),
                        characters: vec![c.clone()],
                        ..Default::default()
                    };
                    let gear = economy::gear::team_inventory(tx, uid, &main).await?;
                    if let Some(look) = Scene::appearance(&main, &gear)
                        .team
                        .and_then(|t| t.char1)
                        .and_then(|c| c.outfit_preset)
                    {
                        looks.push((c.character_id, look));
                    }
                }
                out.push(Event::Owner(
                    1650,
                    pb::OutfitPresetUpdateNotice {
                        status: 1,
                        chars: changed,
                    }
                    .encode_to_vec(),
                ));
                out.push(Event::Wardrobe(looks));
            }
        }
        Ok(out)
    }
    pub(super) async fn restore_consumables(
        &self,
        db: &PgPool,
        p: &Peer,
        main: &mut pb::PlayerMainDataRsp,
        has: bool,
        imported: bool,
    ) -> Result<()> {
        let seed = !imported && main.player_buffs.iter().any(|b| !b.buff_lst.is_empty());
        if !has && !seed {
            main.player_buffs = groups(&States::new());
            deadline(p, &States::new());
            return Ok(());
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        operation_session(&mut tx, uid, p.player.epoch).await?;
        if seed&&sqlx::query("UPDATE of_native_players SET consumables_imported=true WHERE uid=$1 AND NOT consumables_imported").bind(uid).execute(&mut *tx).await?.rows_affected()!=0{
            for group in &main.player_buffs{for b in &group.buff_lst{sqlx::query("INSERT INTO of_native_consumable_effects VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(uid).bind(group.system_type).bind(i64::from(b.buff_id)).bind(b.end_time).execute(&mut *tx).await?;}}
        }
        let mut s = states(&mut tx, uid).await?;
        self.remove_expired(&mut tx, uid, &mut s, now(), false)
            .await?;
        tx.commit().await?;
        main.player_buffs = groups(&s);
        deadline(p, &s);
        Ok(())
    }
    pub(super) async fn expire_consumables(
        &self,
        db: &PgPool,
        scene: &Scene,
        p: &Peer,
    ) -> Result<()> {
        let when = p.consumable_deadline.load(Ordering::Acquire);
        let stamp = now();
        if when == 0 || when > stamp {
            return Ok(());
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        operation_session(&mut tx, uid, p.player.epoch).await?;
        let mut s = states(&mut tx, uid).await?;
        let events = self
            .remove_expired(&mut tx, uid, &mut s, stamp, true)
            .await?;
        tx.commit().await?;
        deadline(p, &s);
        deliver(scene, p, events)
    }
    pub(crate) async fn use_consumable(
        &self,
        db: &PgPool,
        scene: &Scene,
        p: &Peer,
        q: &Packet,
    ) -> Result<bool> {
        let req = pb::ItemUseReq::decode(q.body.clone())?;
        if !self.effects.accepted.contains(&req.item_id) {
            return Ok(false);
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let session = operation_session(&mut tx, uid, p.player.epoch).await?;
        let rec = Receipt::new(uid, session, q);
        if let Some(raw) = rec.prior(&mut tx).await? {
            tx.commit().await?;
            p.send(1960, q.packet_id, raw.into())?;
            return Ok(true);
        }
        let fail = |status| {
            send(
                p,
                1960,
                q.packet_id,
                pb::ItemUseRsp {
                    status,
                    ..Default::default()
                },
            )
        };
        if req.num == 0 || req.choose_item_id != 0 {
            fail(3)?;
            return Ok(true);
        }
        let Some(&(kind, key, duration)) = self.effects.rules.get(&req.item_id) else {
            fail(12)?;
            return Ok(true);
        };
        let mut bag = Trade::load(&mut tx, uid, &[i64::from(req.item_id)]).await?;
        if bag.balance(req.item_id) < i64::from(req.num) {
            fail(13)?;
            return Ok(true);
        }
        let stamp = now();
        let mut s = states(&mut tx, uid).await?;
        let end = s
            .get(&(kind, key))
            .copied()
            .unwrap_or(0)
            .max(stamp)
            .saturating_add(duration.saturating_mul(i64::from(req.num)));
        if end > 253402300799 {
            fail(3)?;
            return Ok(true);
        }
        let mut events = self
            .remove_expired(&mut tx, uid, &mut s, stamp, true)
            .await?;
        let replaced: Vec<_> = s
            .keys()
            .filter_map(|&(k, id)| {
                (k == FOOD
                    && kind == FOOD
                    && id != key
                    && self.effects.families.get(&id) == self.effects.families.get(&key))
                .then_some(id)
            })
            .collect();
        let mut changed = vec![];
        for id in &replaced {
            s.remove(&(kind, *id));
            changed.push(pb::Buff {
                buff_id: *id,
                end_time: 0,
            });
        }
        if !replaced.is_empty() {
            sqlx::query("DELETE FROM of_native_consumable_effects WHERE uid=$1 AND system=$2 AND effect=ANY($3)").bind(uid).bind(kind).bind(replaced.iter().copied().map(i64::from).collect::<Vec<_>>()).execute(&mut *tx).await?;
        }
        if let Err(code) = bag.change(req.item_id, -i64::from(req.num)) {
            fail(code)?;
            return Ok(true);
        }
        sqlx::query("INSERT INTO of_native_consumable_effects VALUES($1,$2,$3,$4) ON CONFLICT(uid,system,effect) DO UPDATE SET ends=excluded.ends").bind(uid).bind(kind).bind(i64::from(key)).bind(end).execute(&mut *tx).await?;
        changed.push(pb::Buff {
            buff_id: key,
            end_time: end,
        });
        s.insert((kind, key), end);
        events.push(Event::Owner(
            1400,
            bag.save(&mut tx, uid).await?.encode_to_vec(),
        ));
        events.push(Event::Owner(
            1880,
            pb::PlayerBuffNotice {
                status: 1,
                player_buffs: vec![pb::PlayerBuff {
                    system_type: kind,
                    buff_lst: changed,
                }],
            }
            .encode_to_vec(),
        ));
        if !replaced.is_empty() {
            events.push(Event::Scene(kind, replaced, false))
        }
        events.push(Event::Scene(kind, vec![key], true));
        if kind == FOOD {
            for (id, _, body) in economy::life::food_eaten(&mut tx, uid, req.num, stamp).await? {
                events.push(Event::Owner(id, body));
            }
            for (id, body) in economy::prayer::record(&mut tx, uid, 75, &[], req.num).await? {
                events.push(Event::Owner(id, body));
            }
        }
        let response = pb::ItemUseRsp {
            status: 1,
            ..Default::default()
        }
        .encode_to_vec();
        rec.save(&mut tx, &response).await?;
        tx.commit().await?;
        deadline(p, &s);
        deliver(scene, p, events)?;
        p.send(1960, q.packet_id, response.into())?;
        Ok(true)
    }
}
