//! Native material-dungeon and quick-acquisition purchases share the character's inventory transaction.
use super::*;
mod material;
use crate::economy::payments::{Receipt, Trade};
use catalog::num;
use serde_json::Value;
struct Plan {
    cost: u32,
    amount: u32,
    mode: u32,
    monster: u32,
    rolls: usize,
    stacks: BTreeMap<u32, i64>,
    gear: Vec<u32>,
}
pub(super) struct Sweep {
    plans: HashMap<u32, Plan>,
    quick: HashMap<u32, Vec<Tier>>,
    levels: HashMap<u32, u32>,
}
struct Tier {
    level: u32,
    count: u32,
    vitality: u32,
    stars: u32,
}
fn table(root: &Path, file: &str, key: &str) -> Result<HashMap<u32, Value>> {
    Ok(catalog::rows(root, file, key)?
        .into_iter()
        .map(|v| (num(&v, "i_d"), v))
        .collect())
}
impl Sweep {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let all = table(root, "Dungeon", "dungeon")?;
        let tags = table(root, "Item", "item")?;
        let manual = table(root, "Manual", "manual_show_reward")?;
        let released: HashSet<_> = catalog::rows(root, "ReleasedEquipment", "equipment_ids")?
            .into_iter()
            .filter_map(|v| Some(v.as_u64()? as u32))
            .collect();
        let mut plans = HashMap::new();
        for (&did, c) in &all {
            if !c["is_can_sweep"].as_bool().unwrap_or(false)
                && c["is_can_sweep"].as_u64().unwrap_or(0) == 0
            {
                continue;
            }
            let mut visited = HashSet::new();
            let mut cur = Some(c);
            let mut preview = None;
            while let Some(row) = cur {
                if !visited.insert(num(row, "i_d")) {
                    break;
                }
                if preview.is_none() {
                    preview = manual.get(&num(row, "show_reward_i_d"))
                }
                cur = all.get(&num(row, "dungeon_i_d"));
            }
            let rolls = visited.len().min(6);
            let mut stacks = BTreeMap::new();
            let mut gear = vec![];
            for v in preview
                .and_then(|v| v["manual_reward_items"].as_array())
                .into_iter()
                .flatten()
            {
                let id = num(v, "item_i_d");
                if released.contains(&id) {
                    gear.push(id)
                } else if tags
                    .get(&id)
                    .is_some_and(|r| !matches!(num(r, "new_bag_item_tag"), 2 | 3))
                    && v["need_items"].as_array().is_none_or(Vec::is_empty)
                {
                    let n = v["show_num"].as_i64().unwrap_or(1);
                    *stacks.entry(id).or_default() += n * if matches!(id, 1 | 101) {
                        1
                    } else {
                        rolls as i64
                    };
                }
            }
            // The original high-temperature preview groups in of.zip include
            // these released magnifier templates. The legacy resource copy
            // omits them. Keep the exact qualities of each preview group.
            let magnifiers: &[u32] = match preview.map(|row| num(row, "i_d")) {
                Some(300101) => &[1202210, 1202310, 1202410],
                Some(300102) => &[1202310, 1202410, 1202510],
                _ => &[],
            };
            for &id in magnifiers {
                if released.contains(&id)
                    && tags
                        .get(&id)
                        .is_some_and(|row| num(row, "new_bag_item_tag") == 2)
                    && !gear.contains(&id)
                {
                    gear.push(id);
                }
            }
            plans.insert(
                did,
                Plan {
                    cost: num(c, "item_i_d"),
                    amount: num(c, "item_num"),
                    mode: num(c, "new_consumption_mode"),
                    monster: num(c, "monster_lv"),
                    rolls,
                    stacks,
                    gear,
                },
            );
        }
        let quick = table(root, "QuickObtaining", "quick_obtaining")?
            .into_iter()
            .map(|(id, v)| {
                (
                    id,
                    v["quick_obtaining_item"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|t| Tier {
                            level: num(t, "player_level"),
                            count: num(t, "num"),
                            vitality: num(t, "need_vitality"),
                            stars: num(t, "need_specialcurrency"),
                        })
                        .collect(),
                )
            })
            .collect();
        let levels = table(root, "Level", "player_level")?
            .into_iter()
            .map(|(id, v)| (id, num(&v, "reward_i_d")))
            .collect();
        Ok(Self {
            plans,
            quick,
            levels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the original dungeon and equipment resource tables"]
    fn high_temperature_keeps_authored_magnifier_qualities() -> Result<()> {
        let resources = std::env::var("OFSF_RESOURCES")?;
        let root = Path::new(&resources);
        loot::init(root)?;
        let sweep = Sweep::load(root)?;
        let magnifiers = [1202110, 1202210, 1202310, 1202410, 1202510];
        for (id, expected) in [
            (220101, &magnifiers[1..4]),
            (220102, &magnifiers[1..4]),
            (220103, &magnifiers[2..5]),
            (220106, &magnifiers[2..5]),
            (220107, &magnifiers[..0]),
            (220406, &magnifiers[..0]),
            (220506, &magnifiers[..0]),
            (330706, &magnifiers[..0]),
        ] {
            let plan = &sweep.plans[&id];
            let mut present: Vec<_> = plan
                .gear
                .iter()
                .copied()
                .filter(|id| magnifiers.contains(id))
                .collect();
            present.sort_unstable();
            assert_eq!(present.as_slice(), expected, "dungeon {id}");
            for &item in expected {
                for world in 0..=5 {
                    let picks = loot::get()?
                        .sweep_gear(&[item], plan.monster, world, 3, loot::WeaponAffinity::default())
                        .unwrap_or_else(|| panic!("dungeon {id}, template {item}, world {world}"));
                    assert_eq!(picks.len(), 3);
                    assert!(picks.iter().all(|&(template, _)| template == item));
                }
            }
        }
        assert_eq!(sweep.plans[&220106].rolls, 6);
        assert!(sweep.plans[&220107].stacks.contains_key(&1203));
        Ok(())
    }
}
fn fail_body(code: i32) -> Vec<u8> {
    pb::CharacterDeadRsp { status: code }.encode_to_vec()
}
async fn multiple(tx: &mut Tx<'_>, uid: i64, did: u32) -> Result<i64> {
    Ok(sqlx::query_scalar::<_, i32>(
        "SELECT multiplier FROM of_native_dungeon_multiplier WHERE uid=$1 AND did=$2",
    )
    .bind(uid)
    .bind(i64::from(did))
    .fetch_optional(&mut **tx)
    .await?
    .filter(|n| (1..=3).contains(n))
    .unwrap_or(1)
    .into())
}
impl Catalog {
    pub(super) async fn sweep(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<bool> {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let(level,world,session):(i32,i32,i64)=sqlx::query_as("SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let receipt = (q.msg_id != 2303).then(|| Receipt::new(uid, session, q));
        if let Some(r) = &receipt {
            if let Some(b) = r.prior(&mut tx).await? {
                p.send(q.msg_id + 1, q.packet_id, b.into())?;
                return Ok(true);
            }
        }
        let mut frames = Vec::new();
        let raw = match q.msg_id {
            2303 => {
                self.preference(&mut tx, uid, pb::GenericGameBReq::decode(q.body.clone())?)
                    .await?
            }
            1531 => {
                let r = pb::PlayerLevelRewardReq::decode(q.body.clone())?;
                self.claim_level(
                    &mut tx,
                    uid,
                    r.level,
                    world as u32,
                    level as u32,
                    &mut frames,
                )
                .await?
            }
            1355 => {
                let r = pb::ItemSweepReq::decode(q.body.clone())?;
                self.item_sweep(&mut tx, uid, level as u32, r, &mut frames)
                    .await?
            }
            _ => {
                let did = pb::DungeonSweepReq::decode(q.body.clone())?.dungeon_id;
                self.material(&mut tx, s, p, did, world as u32, level as u32, &mut frames)
                    .await?
            }
        };
        if pb::CharacterDeadRsp::decode(raw.as_slice())?.status == 1 {
            if let Some(r) = receipt {
                r.save(&mut tx, &raw).await?;
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
            frames.clear();
        }
        for (id, pid, b) in frames {
            p.send(id, pid, b.into())?;
        }
        p.send(q.msg_id + 1, q.packet_id, raw.into())?;
        Ok(true)
    }
    async fn preference(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        q: pb::GenericGameBReq,
    ) -> Result<Vec<u8>> {
        let mut r = pb::GenericGameBRsp {
            status: 1,
            generic_msg_id: q.generic_msg_id,
            ..Default::default()
        };
        match q.generic_msg_id {
            6 => {
                r.generic_msg_id = 0;
                r.params.push(pb::CommonParam {
                    int_value: 1003,
                    ..Default::default()
                });
            }
            2 => {
                let did = q
                    .params
                    .first()
                    .and_then(|p| u32::try_from(p.int_value).ok())
                    .unwrap_or_default();
                if !q.param_map.is_empty()
                    || !(1..=2).contains(&q.params.len())
                    || q.params.iter().any(|p| !(0..=1).contains(&p.param_type))
                    || !self.sweep_config.plans.contains_key(&did)
                {
                    r.status = 3
                } else {
                    r.params = q.params;
                    if let Some(p) = r.params.get(1) {
                        if !(1..=3).contains(&p.int_value) {
                            r.status = 3
                        } else {
                            sqlx::query("INSERT INTO of_native_dungeon_multiplier VALUES($1,$2,$3) ON CONFLICT(uid,did) DO UPDATE SET multiplier=excluded.multiplier").bind(uid).bind(i64::from(did)).bind(p.int_value as i32).execute(&mut **tx).await?;
                        }
                    } else {
                        r.params.push(pb::CommonParam {
                            int_value: multiple(tx, uid, did).await?,
                            ..Default::default()
                        })
                    }
                }
            }
            _ => r.status = 2,
        }
        Ok(r.encode_to_vec())
    }
    async fn claim_level(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        asked: u32,
        world: u32,
        level: u32,
        frames: &mut Frames,
    ) -> Result<Vec<u8>> {
        let Some(&reward) = self.sweep_config.levels.get(&asked) else {
            return Ok(fail_body(12));
        };
        if level < asked {
            return Ok(fail_body(220));
        }
        let mut r = pb::PlayerLevelRewardRsp {
            status: 1,
            level: asked,
            ..Default::default()
        };
        if reward != 999999999 {
            let amounts = self.rewards(reward, world, level);
            if amounts.is_empty() {
                return Ok(fail_body(12));
            }
            if !sqlx::query(
                "INSERT INTO of_native_boss_claims VALUES($1,'level',$2) ON CONFLICT DO NOTHING",
            )
            .bind(uid)
            .bind(asked.to_string())
            .execute(&mut **tx)
            .await?
            .rows_affected()
            .eq(&1)
            {
                r.status = 207;
                return Ok(r.encode_to_vec());
            }
            match crate::economy::activity_rewards(tx, uid, &amounts).await? {
                Ok((items, f)) => {
                    r.items = items;
                    frames.extend(f);
                }
                Err(code) => return Ok(fail_body(code)),
            }
        }
        Ok(r.encode_to_vec())
    }
    async fn item_sweep(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        level: u32,
        r: pb::ItemSweepReq,
        frames: &mut Frames,
    ) -> Result<Vec<u8>> {
        if r.item_id == 0 || r.count == 0 {
            return Ok(fail_body(3));
        }
        let Some(t) = self
            .sweep_config
            .quick
            .get(&r.item_id)
            .and_then(|v| {
                v.iter()
                    .filter(|t| t.level <= level)
                    .max_by_key(|t| t.level)
            })
            .filter(|t| t.count > 0)
        else {
            return Ok(fail_body(12));
        };
        if r.count % t.count != 0 {
            return Ok(fail_body(3));
        }
        let batches = i64::from(r.count / t.count);
        let mut trade = Trade::load(tx, uid, &[1, 10, 102, 108, i64::from(r.item_id)]).await?;
        let cost = batches * i64::from(if r.is_sweep { t.vitality } else { t.stars });
        let debits = if r.is_sweep {
            vec![(10, cost)]
        } else {
            let free = trade.balance(102).min(cost);
            vec![(102, free), (108, cost - free)]
        };
        for (id, n) in debits {
            if n > 0 {
                if let Err(code) = trade.change(id, -n) {
                    return Ok(fail_body(code));
                }
            }
        }
        let mut rewards = vec![];
        let xp = if r.is_sweep { cost * 10 } else { 0 };
        for (id, n) in [(r.item_id, i64::from(r.count)), (1, xp)] {
            if n > 0 {
                match trade.change(id, n) {
                    Ok(item) => rewards.push(item),
                    Err(code) => return Ok(fail_body(code)),
                }
            }
        }
        frames.push((1400, 0, trade.save(tx, uid).await?.encode_to_vec()));
        if let Some(v) = crate::economy::experience(tx, uid, xp).await? {
            frames.push((1520, 0, v.encode_to_vec()));
        }
        Ok(pb::ItemSweepRsp { status: 1, rewards }.encode_to_vec())
    }
    #[allow(clippy::too_many_arguments)]
    async fn material(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        did: u32,
        world: u32,
        level: u32,
        frames: &mut Frames,
    ) -> Result<Vec<u8>> {
        let uid = i64::from(p.player.uid);
        let Some(st) = self.stages.get(&did) else {
            return Ok(fail_body(3));
        };
        let Some(c) = self.sweep_config.plans.get(&did) else {
            return Ok(fail_body(302));
        };
        if s.dungeon(p).is_some()
            || level < st.level
            || (st.prior > 0 && data(tx, uid, st.prior).await?.finish_times == 0)
        {
            return Ok(fail_body(302));
        }
        let n = multiple(tx, uid, did).await?;
        let mut keys: Vec<i64> = c.stacks.keys().map(|k| i64::from(*k)).collect();
        keys.push(i64::from(c.cost));
        let mut trade = Trade::load(tx, uid, &keys).await?;
        if let Err(code) = trade.change(c.cost, -(i64::from(c.amount) * n)) {
            return Ok(fail_body(code));
        }
        if c.stacks.is_empty()
            || (c.stacks.len() == 1 && c.stacks.contains_key(&1) && c.gear.is_empty())
        {
            return Ok(fail_body(12));
        }
        let mut r = pb::DungeonSweepRsp {
            status: 1,
            rewards: vec![],
        };
        for (&id, &qty) in &c.stacks {
            match trade.grant_many(id, qty * n, None) {
                Ok(v) => r.rewards.extend(v),
                Err(code) => return Ok(fail_body(code)),
            }
        }
        if !c.gear.is_empty() {
            let affinity = loot::WeaponAffinity::load(tx, uid).await?;
            let Some(pool) =
                loot::get()?.sweep_gear(&c.gear, c.monster, world, c.rolls * n as usize, affinity)
            else {
                return Ok(fail_body(12));
            };
            for (id, lv) in pool {
                match trade.grant(id, Some(lv)) {
                    Ok(d) => r.rewards.push(d),
                    Err(code) => return Ok(fail_body(code)),
                }
            }
        }
        let pack = trade.save(tx, uid).await?;
        frames.push((1400, 0, pack.encode_to_vec()));
        let xp = c.stacks.get(&1).copied().unwrap_or(0) * n;
        if let Some(v) = crate::economy::experience(tx, uid, xp).await? {
            frames.push((1520, 0, v.encode_to_vec()));
        }
        let mut d = data(tx, uid, did).await?;
        d.finish_times = d.finish_times.saturating_add(1);
        d.last_finish_time = stamp();
        save(tx, uid, &d).await?;
        completion_events(tx, p, did, st.mission, frames).await?;
        Ok(r.encode_to_vec())
    }
}
