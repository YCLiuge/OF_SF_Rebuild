//! Authored outdoor discoveries and their per-character reward ledger.
use super::*;
use crate::{
    economy::{grants, shop},
    scene::Scene,
};
use anyhow::Result;
pub(crate) mod gather;
pub(crate) mod ground;
mod recovery;
pub(crate) use recovery::recover_personal;

const LEVEL: [&str; 10] = [
    "",
    "file",
    "collect_item",
    "book",
    "tape",
    "portal",
    "data",
    "photo",
    "crystal",
    "photo_item",
];
#[derive(Default)]
struct Collect {
    kind: u32,
    pickup: u32,
    reward: u32,
    maps: Vec<u32>,
}
#[derive(Default)]
struct Atlas {
    items: Map<u32, Collect>,
    levels: Map<(u32, u32), Vec<(u32, u32)>>,
    maps: Set<u32>,
    goals: Map<(u32, u32), Vec<(u32, u32)>>,
    exact: Map<u32, Vec<(u32, u32)>>,
}
static ATLAS: OnceLock<Atlas> = OnceLock::new();
fn atlas() -> Result<&'static Atlas, sqlx::Error> {
    ATLAS
        .get()
        .ok_or_else(|| invalid("outdoor collection rules missing"))
}
fn region(id: u32) -> u32 {
    match id / 1000 % 100 {
        0 => 100,
        99 => 9999,
        51 => 1001,
        52 => 1002,
        53 => 1003,
        n => n,
    }
}
fn conditions(kind: u32) -> &'static [u32] {
    match kind {
        1 => &[12, 91],
        2 => &[13, 98],
        3 => &[14, 94],
        4 => &[15, 93],
        5 => &[16, 100, 141],
        6 => &[17, 92],
        7 => &[97],
        8 => &[95],
        _ => &[],
    }
}
pub(super) fn load(dir: &Path) -> Result<(), sqlx::Error> {
    gather::load(dir)?;
    ground::load(dir)?;
    let mut a = Atlas::default();
    let defs = catalog::sheet(dir, "CollectionItem")?;
    let items = catalog::table(&catalog::sheet(dir, "Item")?, "item");
    let manual = [(1, "file"), (2, "item"), (3, "book"), (6, "data")]
        .into_iter()
        .map(|(k, s)| (k, catalog::table(&defs, &format!("collection_item_{s}"))))
        .collect::<Map<_, _>>();
    for (id, r) in catalog::table(&defs, "collection_item") {
        let kind = num(&r, "new_collection_type", 0);
        let reward = manual
            .get(&kind)
            .and_then(|t| t.get(&num(&r, "relate_i_d", 0)))
            .map_or(0, |r| num(r, "reward_i_d", 0));
        a.items.insert(
            id,
            Collect {
                kind,
                reward,
                pickup: items.get(&id).map_or(0, |r| num(r, "text_i_d", 0)),
                maps: vec![],
            },
        );
    }
    let points = catalog::sheet(dir, "StoryMapPoints")?;
    for (map, groups) in points
        .as_object()
        .ok_or_else(|| invalid("field marker table missing"))?
    {
        let map = map.parse().map_err(|_| invalid("invalid map id"))?;
        for (k, points) in groups.as_object().into_iter().flatten() {
            if k == "12" {
                continue;
            }
            for id in points
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
            {
                if let Some(r) = a.items.get_mut(&(id as u32)) {
                    if !r.maps.contains(&map) {
                        r.maps.push(map);
                    }
                }
            }
        }
    }
    let levels = catalog::sheet(dir, "Level")?;
    for (kind, s) in LEVEL.iter().enumerate().skip(1) {
        let tab = format!("{s}_level");
        for (map, rule) in catalog::table(&levels, &tab) {
            if kind == 1 {
                a.maps.insert(map);
            }
            a.levels.insert(
                (map, kind as u32),
                list(&rule, &format!("{tab}_info"))
                    .iter()
                    .map(|v| (num(v, "level", 0), num(v, "need_exp", 0)))
                    .collect(),
            );
        }
    }
    let scene = catalog::table(&catalog::sheet(dir, "Scene")?, "scene");
    let areas = catalog::sheet(dir, "Area")?;
    fn regional(v: &Value, out: &mut Set<u32>) {
        match v {
            Value::Object(o) => {
                for (k, v) in o {
                    if k == "achieve_condition_i_d" {
                        if let Some(id) = v.as_u64() {
                            out.insert(id as u32);
                        }
                    } else {
                        regional(v, out);
                    }
                }
            }
            Value::Array(v) => {
                for e in v {
                    regional(e, out)
                }
            }
            _ => {}
        }
    }
    let mut excluded = Set::new();
    regional(&areas, &mut excluded);
    for (id, r) in catalog::table(&catalog::sheet(dir, "Achieve")?, "achieve") {
        if excluded.contains(&id) {
            continue;
        }
        let c = num(&r, "new_achieve_condition", 0);
        let n = num(&r, "count_param", 0);
        let args = list(&r, "param");
        if n == 0 || args.len() > 1 {
            continue;
        }
        let key = args.first().and_then(Value::as_u64).unwrap_or(0) as u32;
        if c == 2 && a.items.contains_key(&key) {
            a.exact.entry(key).or_default().push((id, n));
        } else if (1..=8).any(|k| conditions(k).contains(&c))
            && (args.is_empty() || scene.contains_key(&key))
        {
            a.goals.entry((c, key)).or_default().push((id, n));
        }
    }
    ATLAS
        .set(a)
        .map_err(|_| invalid("duplicate collection index"))
}
#[derive(Default, Debug)]
pub(crate) struct Collections {
    collected: Map<(u32, u32), pb::PbCollectionRewardData>,
    origins: Map<u32, u32>,
}
impl Collections {
    fn remember(&mut self, c: &Collect, origin: u32, v: pb::PbCollectionRewardData) {
        if c.maps.is_empty() {
            let map = *self.origins.entry(v.item_id).or_insert(origin);
            self.collected.insert((map, v.item_id), v);
        } else {
            for &map in &c.maps {
                self.collected.insert((map, v.item_id), v);
            }
        }
    }
}
#[derive(Default, Debug)]
pub(crate) struct Field {
    pub(crate) collections: Collections,
    gather: gather::Saved,
    gather_day: i64,
    drops: ground::Drops,
}
pub(crate) async fn read_collections(db: &mut sqlx::PgConnection, uid: i64) -> Result<Collections> {
    let mut state = Collections::default();
    let entries:Vec<(i64,i32,Vec<u8>,Option<i64>)>=sqlx::query_as("SELECT c.item,c.kind,c.payload,f.scene FROM of_native_world_collections c LEFT JOIN of_native_collection_origin f USING(uid,item) WHERE c.uid=$1").bind(uid).fetch_all(db).await?;
    for (id, kind, b, origin) in entries {
        let id = id as u32;
        let v = pb::PbCollectionRewardData::decode(b.as_slice())?;
        if let Some(c) = atlas()?
            .items
            .get(&id)
            .filter(|i| i.kind == kind as u32 && v.item_id == id)
        {
            state.remember(c, origin.map_or_else(|| region(id), |i| i as u32), v);
        }
    }
    Ok(state)
}
pub(crate) async fn prepare(pool: &PgPool, p: &Peer) -> Result<()> {
    let uid = i64::from(p.player.uid);
    let gather = gather::read(pool, uid).await?;
    let gather_day = gather::day();
    let drops = ground::read(pool, uid).await?;
    let collections = read_collections(&mut *pool.acquire().await?, uid).await?;
    let state = Field {
        collections,
        gather,
        gather_day,
        drops,
    };
    *p.field_data.lock().unwrap() = state;
    Ok(())
}
fn visible(c: &Collect, origin: u32, map: u32) -> bool {
    if c.maps.is_empty() {
        origin == map
    } else {
        c.maps.contains(&map)
    }
}
fn fill_level(a: &Atlas, map: u32, g: &mut pb::CollectionData, count: u32) {
    g.level = 1;
    g.exp = count;
    if let Some(v) = a.levels.get(&(map, g.r#type)) {
        for &(lv, n) in v {
            if n == 0 || n > g.exp {
                break;
            }
            g.exp -= n;
            g.level = lv + 1;
        }
    }
}
pub(crate) fn snapshot(p: &Peer, key: (u32, u32), instance: Option<u32>, base: &mut pb::SceneData) {
    let (map, channel) = key;
    let Some(a) = ATLAS.get() else { return };
    let state = p.field_data.lock().unwrap();
    gather::overlay(&state.gather, gather::day(), map, instance, base);
    if instance.is_none() {
        base.drop_items.extend(
            state
                .drops
                .range((map, channel, 0)..=(map, channel, u32::MAX))
                .map(|(_, d)| d.clone()),
        );
    }
    overlay_collections(a, &state.collections, map, &mut base.collections);
}

fn overlay_collections(a: &Atlas, state: &Collections, map: u32, groups: &mut Vec<pb::CollectionData>) {
    if groups.is_empty() {
        *groups = (0..12)
            .map(|kind| pb::CollectionData {
                r#type: kind,
                level: 1,
                ..Default::default()
            })
            .collect();
    }
    if state.collected.is_empty() {
        return;
    }
    for (&(_, id), &data) in state.collected.range((map, 0)..=(map, u32::MAX)) {
        let kind = a.items[&id].kind;
        if let Some(g) = groups.iter_mut().find(|g| g.r#type == kind) {
            g.item_map.insert(id, data);
        } else {
            groups.push(pb::CollectionData {
                r#type: kind,
                item_map: std::collections::HashMap::from([(id, data)]),
                ..Default::default()
            });
        }
    }
    for g in groups {
        fill_level(a, map, g, g.item_map.len() as u32);
    }
}

#[cfg(test)]
#[test]
fn field_collections_keep_their_group_when_the_scene_has_sparse_groups() {
    let mut atlas = Atlas::default();
    let mut state = Collections::default();
    for (id, kind) in [(10101001, 1), (10701001, 7)] {
        let rule = Collect { kind, ..Default::default() };
        state.remember(&rule, 1, pb::PbCollectionRewardData { item_id: id, status: 1 });
        atlas.items.insert(id, rule);
    }
    let mut groups = vec![pb::CollectionData { r#type: 7, ..Default::default() }];
    overlay_collections(&atlas, &state, 1, &mut groups);
    assert_eq!(groups[0].r#type, 7);
    assert_eq!(groups[0].item_map[&10701001].status, 1);
    assert_eq!(groups[1].r#type, 1);
    assert_eq!(groups[1].item_map[&10101001].status, 1);
}
async fn goal_counts(
    tx: &mut Tx<'_>,
    uid: i64,
    map: u32,
    c: &Collect,
    id: u32,
    out: &mut Frames,
) -> Result<()> {
    let a = atlas()?;
    let mut targets = a
        .exact
        .get(&id)
        .into_iter()
        .flatten()
        .map(|&(id, n)| (id, 1u32, n))
        .collect::<Vec<_>>();
    for place in [map, 0] {
        let mut scoped = vec![];
        for &condition in conditions(c.kind) {
            scoped.extend(
                a.goals
                    .get(&(condition, place))
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        if scoped.is_empty() {
            continue;
        }
        let n:i64=sqlx::query_scalar("INSERT INTO of_native_field_counters VALUES($1,$2,'collection_count',$3,1) ON CONFLICT(uid,scene,kind,point) DO UPDATE SET count=of_native_field_counters.count+1 RETURNING count").bind(uid).bind(i64::from(place)).bind(i64::from(c.kind)).fetch_one(&mut **tx).await?;
        targets.extend(
            scoped
                .into_iter()
                .map(|(id, goal)| (id, goal.min(n as u32), goal)),
        );
    }
    out.extend(
        crate::progress::observe(
            tx,
            uid,
            targets
                .into_iter()
                .map(|(id, n, _)| (id, u64::from(n)))
                .collect(),
        )
        .await?
        .into_iter()
        .map(|(id, body)| (id, 0, body)),
    );
    Ok(())
}
pub(crate) async fn collect(pool: &PgPool, scene: &Scene, p: &Peer, q: &Packet) -> Result<Frames> {
    let uid = i64::from(p.player.uid);
    let map = scene.location(p).map_or(0, |k| k.0);
    let dungeon = scene.dungeon(p).is_some();
    let a = atlas()?;
    let id = if q.msg_id == 1741 {
        decode::<pb::CollectingReq>(&q.body)?.item_id
    } else {
        decode::<pb::CollectionRewardReq>(&q.body)?.item_id
    };
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let old: Option<(i32, Vec<u8>)> = sqlx::query_as(
        "SELECT kind,payload FROM of_native_world_collections WHERE uid=$1 AND item=$2",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_optional(&mut *tx)
    .await?;
    let mut out = vec![];
    let mut update = None;
    let mut sp = tx.begin().await?;
    let (status, raw) = if q.msg_id == 1741 {
        let mut r = pb::CollectingRsp {
            status: 3,
            ..Default::default()
        };
        if let Some(c) = a.items.get(&id).filter(|c| {
            if c.maps.is_empty() {
                !a.maps.contains(&region(id)) || map == region(id)
            } else {
                !dungeon && c.maps.contains(&map)
            }
        }) {
            r.status = if old.is_some() { 1441 } else { OK };
            if r.status == OK && c.pickup != 0 {
                let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'collection_pickup',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut *sp).await?.rows_affected()>0;
                if !first {
                    r.status = 207
                } else {
                    match grants::activity_rewards(&mut sp, uid, &[(c.pickup, 1)]).await? {
                        Ok((items, frames)) => {
                            r.items = items;
                            out.extend(frames);
                        }
                        Err(s) => r.status = s,
                    }
                }
            }
            if r.status == OK {
                let d = pb::PbCollectionRewardData {
                    item_id: id,
                    status: i32::from(matches!(c.kind, 8 | 9)),
                };
                sqlx::query("INSERT INTO of_native_world_collections VALUES($1,$2,$3,$4)")
                    .bind(uid)
                    .bind(i64::from(id))
                    .bind(c.kind as i32)
                    .bind(d.encode_to_vec())
                    .execute(&mut *sp)
                    .await?;
                sqlx::query("INSERT INTO of_native_collection_origin VALUES($1,$2,$3)")
                    .bind(uid)
                    .bind(i64::from(id))
                    .bind(i64::from(map))
                    .execute(&mut *sp)
                    .await?;
                if !dungeon {
                    let known=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_map_markers WHERE uid=$1 AND scene=$2 AND point=$3)").bind(uid).bind(i64::from(map)).bind(i64::from(id)).fetch_one(&mut *sp).await?;
                    if !known {
                        goal_counts(&mut sp, uid, map, c, id, &mut out).await?;
                    }
                    crate::story::directory::regions::collected(
                        &mut sp, p, map, id, c.kind, &mut out,
                    )
                    .await?;
                }
                let counts=sqlx::query_as::<_,(i64,Option<i64>)>("SELECT w.item,f.scene FROM of_native_world_collections w LEFT JOIN of_native_collection_origin f USING(uid,item) WHERE w.uid=$1 AND w.kind=$2").bind(uid).bind(c.kind as i32).fetch_all(&mut *sp).await?;
                let n = counts
                    .iter()
                    .filter(|&&(i, origin)| {
                        let i = i as u32;
                        a.items.get(&i).is_some_and(|v| {
                            v.kind == c.kind
                                && visible(v, origin.map_or_else(|| region(i), |x| x as u32), map)
                        })
                    })
                    .count();
                let mut group = pb::CollectionData {
                    r#type: c.kind,
                    ..Default::default()
                };
                group.item_map.insert(id, d);
                fill_level(a, map, &mut group, n as u32);
                r.collections.push(group);
                update = Some(d);
            }
        }
        (r.status, r.encode_to_vec())
    } else {
        let mut r = pb::CollectionRewardRsp {
            status: 12,
            ..Default::default()
        };
        if let Some(c) = a.items.get(&id) {
            r.status = 1440;
            if let Some((k, b)) = old {
                let mut d = pb::PbCollectionRewardData::decode(b.as_slice())?;
                r.status = 3;
                if k == c.kind as i32 && d.item_id == id {
                    r.collection_reward_data = Some(d);
                    r.status = 1442;
                    if d.status != 1 {
                        let first=sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,'collection',$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(id)).execute(&mut *sp).await?.rows_affected()>0;
                        if first {
                            r.status = OK;
                            if c.reward > 0 {
                                let prizes = shop::player_reward(&mut sp, uid, c.reward).await?;
                                match grants::activity_rewards(&mut sp, uid, &prizes).await? {
                                    Ok((items, frames)) => {
                                        r.items = items;
                                        out.extend(frames);
                                    }
                                    Err(s) => r.status = s,
                                }
                            }
                        }
                        if r.status == OK || !first {
                            d.status = 1;
                            sqlx::query("UPDATE of_native_world_collections SET payload=$3 WHERE uid=$1 AND item=$2").bind(uid).bind(i64::from(id)).bind(d.encode_to_vec()).execute(&mut *sp).await?;
                            r.collection_reward_data = Some(d);
                            update = Some(d);
                        }
                    }
                }
            }
        }
        (r.status, r.encode_to_vec())
    };
    if status == OK || update.is_some() {
        sp.commit().await?;
    } else {
        sp.rollback().await?;
        out.clear();
    }
    tx.commit().await?;
    if let Some(d) = update {
        p.field_data.lock().unwrap().collections.remember(&a.items[&id], map, d);
    }
    out.push((q.msg_id + 1, q.packet_id, raw));
    Ok(out)
}
