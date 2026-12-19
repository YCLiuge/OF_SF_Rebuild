use super::*;
use rand::seq::SliceRandom;

pub(super) struct Boxes {
    maps: HashMap<(u32, u32), u32>,
    kinds: HashMap<u32, i32>,
    world: BTreeMap<u32, u32>,
    drops: HashMap<u32, Vec<Value>>,
}
impl Boxes {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let mut maps = HashMap::new();
        for s in catalog::rows(root, "ScenesConfigAsset", "Scenes")? {
            let sid = num(&s, "ID");
            for (i, r) in s["CollectionTreasureInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                maps.entry((sid, r["Index"].as_u64().unwrap_or(i as u64) as u32))
                    .or_insert(num(r, "ID"));
            }
        }
        let kinds = catalog::rows(root, "TreasureBox", "treasure_box")?
            .into_iter()
            .map(|v| (num(&v, "i_d"), num(&v, "new_treasure_box_type") as i32))
            .collect();
        let world = catalog::rows(root, "Level", "world_level")?
            .into_iter()
            .map(|v| (num(&v, "level"), num(&v, "monster_level")))
            .collect();
        let drops = catalog::rows(root, "Reward", "reward_item_pool")?
            .into_iter()
            .filter(|v| matches!(num(v, "i_d"), 1000001 | 1000011 | 1000041))
            .map(|v| {
                (
                    num(&v, "i_d"),
                    v["reward_item_pool_group"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect();
        Ok(Self {
            maps,
            kinds,
            world,
            drops,
        })
    }
    fn curve(&self, id: u32, tier: u32, level: u32) -> Result<&Value> {
        let rows = self.drops.get(&id).context("missing field drop pool")?;
        let split = rows
            .len()
            .checked_sub(self.world.len().saturating_sub(1))
            .filter(|n| *n > 0)
            .context("missing field reward curve")?;
        if tier > 0 {
            rows.get(split + tier as usize - 1)
                .context("missing world reward tier")
        } else {
            Ok(rows[..split]
                .iter()
                .find(|v| level <= num(v, "max_level_limit"))
                .unwrap_or(&rows[split - 1]))
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn roll(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        sid: u32,
        id: u32,
        dynamic: bool,
        level: u32,
        selected: u32,
    ) -> Result<Vec<pb::ItemDetail>> {
        let policy = loot::get()?;
        let supply = !dynamic && policy.refresh.get(&id).is_some_and(|n| *n > 0);
        if sid == 100 && dynamic && matches!(id, 3001 | 3002) {
            return Ok(vec![
                policy.preview(101, if id == 3001 { 100 } else { 1000 })?
            ]);
        }
        if !supply && !(dynamic && id == 300000) {
            return policy.roll(tx, uid, id, level, selected).await;
        }
        let (&tier, &cap) = self
            .world
            .range(..=selected)
            .next_back()
            .or_else(|| self.world.first_key_value())
            .context("no world levels")?;
        let cap = if supply {
            match tier {
                3 => {
                    if level < 39 {
                        69
                    } else {
                        79
                    }
                }
                4 => {
                    if level < 42 {
                        79
                    } else {
                        89
                    }
                }
                _ => cap,
            }
        } else {
            cap
        };
        let anchor = if tier > 0 { cap } else { cap.min(level) };
        let band = (anchor.saturating_sub(10).max(1), cap);
        let affinity = loot::WeaponAffinity::load(tx, uid).await?;
        let (coins, gear, extra) = {
            let mut rng = rand::thread_rng();
            let coins = i64::from(num(self.curve(1000001, tier, level)?, "item_max_count"));
            let coins = if supply {
                rng.gen_range((coins * 4 / 5).max(1)..=coins)
            } else {
                coins
            };
            let mut picks = vec![];
            for _ in 0..rng.gen_range(1..=2) {
                let tag = if rng.gen_bool(0.5) { 2 } else { 3 };
                if let Some((template, level)) = policy
                    .field_pick(tag, tier, band, affinity)
                    .or_else(|| policy.field_pick(5 - tag, tier, band, affinity))
                {
                    picks.push((template, Some(level)));
                }
            }
            let mut extra = vec![];
            if supply {
                let stone = self.curve(1000011, tier, level)?;
                extra.push((
                    num(stone, "item_i_d"),
                    rng.gen_range(num(stone, "item_min_count")..=num(stone, "item_max_count")),
                ));
                if rng.gen_bool(0.5) {
                    if let Some(v) = self.drops.get(&1000041).and_then(|v| v.choose(&mut rng)) {
                        extra.push((
                            num(v, "item_i_d"),
                            rng.gen_range(num(v, "item_min_count")..=num(v, "item_max_count")),
                        ));
                    }
                }
            }
            (coins, picks, extra)
        };
        let mut items = vec![policy.preview(101, coins)?];
        items.extend(
            crate::economy::reserve_gear(tx, uid, &gear)
                .await?
                .map_err(|n| anyhow::anyhow!("configured field gear returned {n}"))?,
        );
        for (i, n) in extra {
            items.push(policy.preview(i, i64::from(n))?)
        }
        for i in &mut items {
            i.pack_type = 2;
        }
        Ok(items)
    }
}
pub(super) async fn visible(tx: &mut Tx<'_>, uid: i64, index: u32, channel: u32) -> Result<bool> {
    Ok(sqlx::query_as::<_, (i64, i64)>(
        "SELECT channel,expires FROM of_native_encounter_chest_channels WHERE uid=$1 AND idx=$2",
    )
    .bind(uid)
    .bind(i64::from(index))
    .fetch_optional(&mut **tx)
    .await?
    .is_none_or(|(ch, expiry)| ch == i64::from(channel) && (expiry == 0 || stamp() < expiry)))
}
pub(super) async fn shown(
    tx: &mut Tx<'_>,
    uid: i64,
    scene: u32,
    index: u32,
    channel: u32,
) -> Result<Option<pb::DynamicTreasureBoxBaseData>> {
    if index == 0 || !visible(tx, uid, index, channel).await? {
        return Ok(None);
    }
    let row:Option<(i64,Option<Vec<u8>>)>=sqlx::query_as("SELECT template,payload FROM of_native_field_prizes WHERE uid=$1 AND scene=$2 AND idx=$3 AND NOT claimed").bind(uid).bind(i64::from(scene)).bind(i64::from(index)).fetch_optional(&mut **tx).await?;
    let Some((id, Some(bytes))) = row else {
        return Ok(None);
    };
    let data = pb::TreasureBoxData::decode(bytes.as_slice())?;
    Ok(Some(pb::DynamicTreasureBoxBaseData {
        index,
        box_id: id as u32,
        max_quality: data
            .rewards
            .iter()
            .map(|v| v.extra_quality)
            .max()
            .unwrap_or(0),
    }))
}
impl Catalog {
    pub(in crate::dungeon) async fn field_box(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        q: &Packet,
    ) -> Result<bool> {
        let Some((scene, ch)) = s.location(p) else {
            fail(p, q, 3)?;
            return Ok(true);
        };
        let (index, kind, loc, pick) = if q.msg_id == 1745 {
            let r = pb::TreasureBoxOpenReq::decode(q.body.clone())?;
            (r.treasure_box_index, r.box_type, r.loc_type, None)
        } else {
            let r = pb::TreasureBoxPickupReq::decode(q.body.clone())?;
            (r.box_index, r.box_type, r.loc_type, Some(r.pick_index))
        };
        if loc != 0 || !matches!(kind, 0 | 1) {
            fail(p, q, 3)?;
            return Ok(true);
        }
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        let(level,world,epoch):(i32,i32,i64)=sqlx::query_as("SELECT level,coalesce(world_selected,0),coalesce(economic_session,epoch) FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).fetch_one(&mut *tx).await?;
        let rec = crate::economy::payments::Receipt::scoped(uid, epoch, q, &[scene, ch]);
        if let Some(b) = rec.prior(&mut tx).await? {
            p.send(q.msg_id + 1, q.packet_id, b.into())?;
            return Ok(true);
        }
        if kind == 1 && !visible(&mut tx, uid, index, ch).await? {
            fail(p, q, 3)?;
            return Ok(true);
        }
        let table = if kind == 1 {
            "of_native_field_prizes"
        } else {
            "of_native_field_boxes"
        };
        let sid = i64::from(scene);
        let idx = i64::from(index);
        let old: Option<(i64, Option<Vec<u8>>, i64)> = sqlx::query_as(&format!(
            "SELECT template,payload,refresh FROM {table} WHERE uid=$1 AND scene=$2 AND idx=$3"
        ))
        .bind(uid)
        .bind(sid)
        .bind(idx)
        .fetch_optional(&mut *tx)
        .await?;
        let c = &cfg()?.boxes;
        let template = old.as_ref().map(|r| r.0 as u32).or_else(|| {
            (kind == 0)
                .then(|| c.maps.get(&(scene, index)).copied())
                .flatten()
        });
        let Some(template) = template else {
            fail(p, q, 841)?;
            return Ok(true);
        };
        let mut previous = old
            .and_then(|(_, b, _)| b)
            .map(|b| pb::TreasureBoxData::decode(b.as_slice()))
            .transpose()?;
        let mut frames = vec![];
        let now = stamp();
        let mut dirty = false;
        let policy = loot::get()?;
        let duration = if kind == 0 {
            policy.refresh.get(&template).copied().unwrap_or(0)
        } else {
            0
        };
        let (body, data) = if let Some(i) = pick {
            let Some(mut b) = previous else {
                fail(p, q, 841)?;
                return Ok(true);
            };
            let take = if i == -1 {
                std::mem::take(&mut b.rewards)
            } else if (1..=b.rewards.len() as i32).contains(&i) {
                vec![b.rewards.remove(i as usize - 1)]
            } else {
                fail(p, q, 3)?;
                return Ok(true);
            };
            let (items, f) = match bag::receive(&mut tx, uid, &take).await? {
                Ok(r) => r,
                Err(code) => {
                    fail(p, q, code)?;
                    return Ok(true);
                }
            };
            frames.extend(f);
            dirty = true;
            (
                pb::TreasureBoxPickupRsp { status: 1, items }.encode_to_vec(),
                b,
            )
        } else {
            if previous.as_ref().is_some_and(|b| {
                (b.next_refresh_time > 0 && b.next_refresh_time <= now)
                    || (duration > 0 && b.next_refresh_time == 0 && b.rewards.is_empty())
            }) {
                previous = None;
            }
            let mut b = if let Some(b) = previous {
                b
            } else {
                dirty = true;
                let rewards = c
                    .roll(
                        &mut tx,
                        uid,
                        scene,
                        template,
                        kind == 1,
                        level as u32,
                        world as u32,
                    )
                    .await?;
                for (event, params) in [(119, vec![]), (3, vec![sid])] {
                    frames.extend(
                        crate::economy::prayer::record(&mut tx, uid, event, &params, 1)
                            .await?
                            .into_iter()
                            .map(|(id, b)| (id, 0, b)),
                    );
                }
                pb::TreasureBoxData {
                    index,
                    box_id: template,
                    state: 1,
                    r#type: c.kinds.get(&template).copied().unwrap_or(0),
                    rewards,
                    ..Default::default()
                }
            };
            if duration > 0 && b.next_refresh_time == 0 {
                dirty = true;
                b.next_refresh_time = now + policy.refresh_duration(&mut tx, uid, scene, duration).await?;
            }
            (
                pb::TreasureBoxOpenRsp {
                    status: 1,
                    items: b.rewards.clone(),
                    next_refresh_time: b.next_refresh_time * 1000,
                }
                .encode_to_vec(),
                b,
            )
        };
        if dirty {
            sqlx::query(&format!("INSERT INTO {table}(uid,scene,idx,template,payload,claimed,refresh) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(uid,scene,idx) DO UPDATE SET payload=excluded.payload,claimed=excluded.claimed,refresh=excluded.refresh")).bind(uid).bind(sid).bind(idx).bind(i64::from(template)).bind(data.encode_to_vec()).bind(data.rewards.is_empty()).bind(data.next_refresh_time).execute(&mut *tx).await?;
        }
        let mut after_open=vec![];
        if pick.is_none() && !data.rewards.is_empty() && ((kind==1 && template==300000) || (kind==0 && data.next_refresh_time>0)) {
            crate::economy::life::field::gather::chest_fragments(&mut tx,uid,scene,kind==1,index,data.next_refresh_time,&mut after_open).await?;
        }
        rec.save(&mut tx, &body).await?;
        tx.commit().await?;
        if kind == 1 && pick.is_some() && data.rewards.is_empty() {
            let mut view = p.field_view.lock().unwrap();
            for (&(m, _), entry) in &mut view.markers {
                if m == scene && entry.0 == index {
                    entry.3 = 0;
                }
            }
        }
        if kind == 0 {
            p.field_view
                .lock()
                .unwrap()
                .boxes
                .entry(scene)
                .or_default()
                .insert(index, data);
        }
        for (id, pid, b) in frames {
            p.send(id, pid, b.into())?;
        }
        p.send(q.msg_id + 1, q.packet_id, body.into())?;
        for (id,no,body) in after_open {p.send(id,no,body.into())?;}
        Ok(true)
    }
}
