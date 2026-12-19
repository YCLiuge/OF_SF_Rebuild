//! Moonstone pages, configured node grants, and the exploration ability ledger.
//! Untouched characters share the original realm's fully opened starter tree.
mod ability;
pub(crate) use ability::levels as ability_levels;
use super::{native, send, Frames, Tx};
use crate::{
    economy::{self, payments::Trade},
    network::Peer,
    proto as pb,
    wire::Packet,
};
use anyhow::{anyhow, Result};
use prost::Message;
use serde::Deserialize;
use sqlx::PgPool;
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    sync::LazyLock,
};

#[derive(Deserialize)]
struct Node {
    cost: (u32, i64),
    adjacent: Vec<u32>,
    goals: Vec<u32>,
    grant: Vec<(u32, i64)>,
}
#[derive(Deserialize)]
struct Page {
    item: u32,
    access: u32,
    minimum: usize,
    grants_tickets: bool,
    boxes: Map<u32, Node>,
    claims: Vec<u32>,
}
#[derive(Deserialize)]
struct Ability {
    manual: u32,
    levels: Map<u32, (u32, i64, u32)>,
}
#[derive(Deserialize)]
struct Rules {
    pages: Map<u32, Page>,
    goals: Map<u32, (u32, u64, u32)>,
    materialized: Set<u32>,
    abilities: Map<u32, Ability>,
    learn: Map<u32, u32>,
    unlocks: Map<u32, u32>,
}
static RULES: LazyLock<Rules> = LazyLock::new(|| {
    serde_json::from_str(include_str!("badges.json")).expect("checked Moonstone catalog")
});
const SPRINT_UNLOCK: u32 = 101000004;

fn permanent_node_item(id: u32) -> Result<bool> {
    // Sprint is stored as currency even though it unlocks a permanent action.
    use pb::EBagItemTag::{AbilityItem, UnlockAbilityItem, UnlockItem};
    Ok(id == SPRINT_UNLOCK
        || matches!(
            economy::item_tag(id)?.and_then(|tag| pb::EBagItemTag::try_from(tag).ok()),
            Some(UnlockItem | AbilityItem | UnlockAbilityItem)
        ))
}

async fn active_pages(tx: &mut Tx<'_>, uid: i64) -> Result<Map<u32, Vec<u32>>> {
    let mut pages: Map<_, _> = RULES
        .pages
        .iter()
        .map(|(&id, page)| {
            let active = page
                .boxes
                .iter()
                .filter_map(|(&id, node)| (!node.grant.is_empty()).then_some(id))
                .collect();
            (id, active)
        })
        .collect();
    let custom: Vec<(i64, Vec<i64>)> =
        sqlx::query_as("SELECT page,nodes FROM of_native_badge_pages WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut **tx)
            .await?;
    for (page, nodes) in custom {
        pages.insert(page as u32, nodes.into_iter().map(|v| v as u32).collect());
    }
    Ok(pages)
}

pub(crate) async fn restore_effects(
    pool: &PgPool,
    p: &Peer,
    starter_inventory: bool,
    full_repair: bool,
) -> Result<bool> {
    use std::sync::atomic::Ordering;
    // Repeated main-data requests on the same peer reuse the repaired inventory.
    // A failed transaction must leave the next request free to retry.
    if p.badge_effects_checked.load(Ordering::Acquire) {
        return Ok(false);
    }
    let uid = i64::from(p.player.uid);
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    let repaired = if full_repair {
        !economy::permanent::restore_owned(&mut tx, uid).await?.is_empty()
    } else {
        !restore_items(&mut tx, uid, !starter_inventory).await?.is_empty()
    };
    tx.commit().await?;
    p.badge_effects_checked.store(true, Ordering::Release);
    Ok(repaired)
}

/// Explicit pages from an older save override starter defaults. Complete
/// their reward nodes without replacing custom nodes or paying loot twice.
pub(crate) async fn complete_nodes(tx: &mut Tx<'_>, uid: i64) -> Result<Vec<pb::ItemDetail>> {
    let mut pages = active_pages(tx, uid).await?;
    for (&id, page) in &RULES.pages {
        let active = pages.entry(id).or_default();
        let mut seen: Set<_> = active.iter().copied().collect();
        let previous = active.len();
        active.extend(page.boxes.iter().filter_map(|(&key, node)| {
            (!node.grant.is_empty() && seen.insert(key)).then_some(key)
        }));
        if active.len() != previous {
            save_page(tx, uid, id, active.clone()).await?;
        }
    }
    restore_items(tx, uid, true).await
}

async fn restore_items(tx: &mut Tx<'_>, uid: i64, include_tree: bool) -> Result<Vec<pb::ItemDetail>> {
    let mut effects = ability::earned_effects(tx, uid).await?;
    // A pristine starter already contains every permanent node item.
    if include_tree {
        for (page, nodes) in active_pages(tx, uid).await? {
            let Some(page) = RULES.pages.get(&page) else { continue };
            for &(id, _) in nodes.iter().filter_map(|key| page.boxes.get(key)).flat_map(|node| &node.grant) {
                if permanent_node_item(id)? {
                    effects.insert(id);
                }
            }
        }
    }
    if effects.is_empty() {
        return Ok(Vec::new());
    }
    let keys: Vec<_> = effects.iter().copied().map(i64::from).collect();
    let mut trade = Trade::load(tx, uid, &keys).await?;
    let restored = ability::fill_effects(&mut trade, effects)
        .map_err(|status| anyhow!("badge effect repair returned {status}"))?;
    if restored.is_empty() {
        return Ok(Vec::new());
    }
    Ok(trade.save(tx, uid).await?.items)
}

async fn save_page(tx: &mut Tx<'_>, uid: i64, page: u32, nodes: Vec<u32>) -> Result<()> {
    sqlx::query("INSERT INTO of_native_badge_pages VALUES($1,$2,$3) ON CONFLICT(uid,page) DO UPDATE SET nodes=excluded.nodes")
        .bind(uid).bind(i64::from(page)).bind(nodes.into_iter().map(i64::from).collect::<Vec<_>>()).execute(&mut **tx).await?;
    Ok(())
}
async fn mark(tx: &mut Tx<'_>, uid: i64, kind: &str, key: u32) -> Result<bool> {
    Ok(
        sqlx::query("INSERT INTO of_native_goal_claims VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(uid)
            .bind(kind)
            .bind(i64::from(key))
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1,
    )
}
pub(crate) async fn import(tx: &mut Tx<'_>, uid: i64, r: pb::AbilityBadgeListRsp) -> Result<()> {
    anyhow::ensure!(r.status == 1, "invalid badge projection");
    for page in r.ability_badge_pages {
        save_page(tx, uid, page.page, page.active_box_ids).await?;
        if page.is_reward {
            mark(tx, uid, "badge_page", page.page).await?;
        }
    }
    for id in r.ability_badge_reward_achieve_ids {
        mark(tx, uid, "badge_achieve", id).await?;
    }
    Ok(())
}

struct State {
    pages: Map<u32, Vec<u32>>,
    claimed: Set<u32>,
    rewarded: Set<u32>,
    counts: Map<u32, u64>,
}
impl State {
    async fn load(tx: &mut Tx<'_>, uid: i64) -> Result<Self> {
        let pages = active_pages(tx, uid).await?;
        let history:Vec<(String,i64)>=sqlx::query_as("SELECT system,key FROM of_native_goal_claims WHERE uid=$1 AND system IN ('badge_page','badge_achieve')").bind(uid).fetch_all(&mut **tx).await?;
        let mut claimed = Set::new();
        let mut rewarded = Set::new();
        for (k, id) in history {
            if k == "badge_page" {
                rewarded.insert(id as u32);
            } else {
                claimed.insert(id as u32);
            }
        }
        let ids = RULES
            .goals
            .keys()
            .copied()
            .map(i64::from)
            .collect::<Vec<_>>();
        let stored:Vec<(i64,i64)>=sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(ids).fetch_all(&mut **tx).await?;
        let counts = stored
            .into_iter()
            .map(|(id, n)| (id as u32, n as u64))
            .collect();
        Ok(Self {
            pages,
            claimed,
            rewarded,
            counts,
        })
    }
    async fn observed(&mut self, tx: &mut Tx<'_>, uid: i64, keys: Vec<u32>) -> Result<()> {
        let relevant:Vec<_>=keys.into_iter().filter_map(|key|{
            let &(kind,_,param)=RULES.goals.get(&key)?;
            matches!(kind,36|44).then_some((key,kind,param))
        }).collect();
        if relevant.is_empty(){return Ok(())}
        let items:Vec<_>=relevant.iter().filter(|r|r.1==44).map(|r|i64::from(r.2)).collect();
        let (level,stacks):(i32,Vec<Vec<u8>>)=sqlx::query_as("SELECT level,ARRAY(SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)) FROM of_native_players WHERE uid=$1")
            .bind(uid).bind(items).fetch_one(&mut **tx).await?;
        let mut owned=Set::new();
        for raw in stacks{
            if let Some(i)=pb::ItemDetail::decode(raw.as_slice())?.main_item{
                if matches!(i.item,Some(pb::item_info::Item::BaseItem(b)) if b.num>0){owned.insert(i.item_id);}
            }
        }
        let mut ids=vec![];let mut values=vec![];
        for (key,kind,param) in relevant {
            let value=if kind==36{level as u64}else{u64::from(owned.contains(&param))};
            if value > self.counts.get(&key).copied().unwrap_or_default() {
                ids.push(i64::from(key));values.push(value as i64);
                self.counts.insert(key, value);
            }
        }
        if !ids.is_empty(){
            sqlx::query("INSERT INTO of_native_econ_achievements AS a SELECT $1,* FROM unnest($2::bigint[],$3::bigint[]) ON CONFLICT(uid,achievement) DO UPDATE SET count=excluded.count WHERE a.count<excluded.count")
                .bind(uid).bind(ids).bind(values).execute(&mut **tx).await?;
        }
        Ok(())
    }
    fn done(&self, key: u32) -> bool {
        RULES
            .goals
            .get(&key)
            .is_some_and(|r| r.1 > 0 && self.counts.get(&key).copied().unwrap_or_default() >= r.1)
    }
    fn list(&self, scene: u32) -> pb::AbilityBadgeListRsp {
        let visible = |key: &u32| {
            RULES.materialized.contains(key) || RULES.pages.values().any(|p| p.claims.contains(key))
        };
        let mut claimed: Vec<_> = self.claimed.iter().copied().collect();
        claimed.sort_by_key(u32::to_string); // SQLite orders the original text receipt keys.
        pb::AbilityBadgeListRsp {
            status: 1,
            ability_badge_pages: RULES
                .pages
                .keys()
                .filter(|&&id| scene == 0 || id == scene)
                .map(|&page| pb::AbilityBadgePageInfo {
                    page,
                    is_reward: self.rewarded.contains(&page),
                    active_box_ids: self.pages[&page].clone(),
                })
                .collect(),
            ability_badge_achieves: self
                .counts
                .iter()
                .filter(|(key, n)| visible(key) && (**n > 0 || RULES.materialized.contains(key)))
                .map(|(&achieve_id, &count)| pb::Achieve { achieve_id, count })
                .collect(),
            ability_badge_reward_achieve_ids: claimed,
        }
    }
}
pub(super) async fn owned(tx: &mut Tx<'_>, uid: i64, id: u32) -> Result<bool> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2")
        .bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
    Ok(
        matches!(raw.as_deref().map(pb::ItemDetail::decode).transpose()?.and_then(|d|d.main_item).and_then(|i|i.item),Some(pb::item_info::Item::BaseItem(b)) if b.num>0),
    )
}
async fn functions(tx: &mut Tx<'_>, uid: i64) -> Result<Set<u32>> {
    let (raw, added): (Option<Vec<u8>>, Vec<i64>) =
        sqlx::query_as("SELECT main_snapshot,badge_functions FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let mut ids: Set<_> = pb::PlayerMainDataRsp::decode(
        raw.as_deref()
            .unwrap_or(include_bytes!("../../content/starter-plaza-main.pb")),
    )?
    .unlock_functions
    .into_iter()
    .collect();
    ids.extend(added.into_iter().map(|v| v as u32));
    Ok(ids)
}
pub(super) async fn add_functions(
    tx: &mut Tx<'_>,
    uid: i64,
    items: Vec<u32>,
    out: &mut Frames,
) -> Result<()> {
    let ids: Vec<_> = items
        .into_iter()
        .filter_map(|i| RULES.unlocks.get(&i).copied())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut old = functions(tx, uid).await?;
    let added: Vec<_> = ids.into_iter().filter(|id| old.insert(*id)).collect();
    if !added.is_empty() {
        sqlx::query("UPDATE of_native_players SET badge_functions=badge_functions||$2::bigint[] WHERE uid=$1")
            .bind(uid).bind(added.iter().copied().map(i64::from).collect::<Vec<_>>()).execute(&mut **tx).await?;
        out.push(native(
            1600,
            0,
            pb::PlayerUnlockFunctionNotice {
                status: 1,
                unlock_functions: added,
            },
        ));
    }
    Ok(())
}
async fn access(tx: &mut Tx<'_>, uid: i64, page: &Page) -> Result<bool> {
    if owned(tx, uid, page.access).await? {
        return Ok(true);
    }
    let Some(unlock) = RULES.unlocks.get(&page.access) else {
        return Ok(false);
    };
    Ok(functions(tx, uid).await?.contains(unlock))
}
async fn grant(
    tx: &mut Tx<'_>,
    uid: i64,
    rewards: &[(u32, i64)],
    cost: Option<pb::ItemDetail>,
    out: &mut Frames,
) -> Result<Vec<pb::ItemDetail>> {
    let (items, frames) = if rewards.is_empty() {
        // The node may only need to publish its cost for an older inventory.
        (Vec::new(), Vec::new())
    } else {
        economy::code_rewards(tx, uid, rewards)
            .await?
            .map_err(|e| anyhow!("badge award returned {e}"))?
    };
    let mut pack = pb::PackNotice {
        status: 1,
        items: cost.into_iter().collect(),
        ..Default::default()
    };
    for frame in frames {
        if frame.0 == 1400 {
            pack.items
                .extend(pb::PackNotice::decode(frame.2.as_slice())?.items);
        } else {
            out.push(frame);
        }
    }
    if !pack.items.is_empty() {
        crate::dungeon::bag::ability_capacity(tx, uid, &mut pack).await?;
        out.insert(0, native(1400, 0, pack));
    }
    Ok(items)
}
async fn unlock_node(tx: &mut Tx<'_>, uid: i64, node: &Node, out: &mut Frames) -> Result<()> {
    // A pre-existing item can still be missing its learned ability or menu entry.
    for (item, _) in &node.grant {
        if let Some(&ability) = RULES.learn.get(item) {
            if sqlx::query("INSERT INTO of_native_learned_abilities(uid,ability) VALUES($1,$2) ON CONFLICT DO NOTHING").bind(uid).bind(i64::from(ability)).execute(&mut **tx).await?.rows_affected()==1{
                out.push(native(1616,0,pb::PlayerAbilityUnlockNotice{status:1,ability_id:ability}));
            }
        }
    }
    add_functions(tx, uid, node.grant.iter().map(|r| r.0).collect(), out).await
}
async fn activate(
    tx: &mut Tx<'_>,
    p: &Peer,
    s: &mut State,
    q: pb::AbilityBadgePageBoxActiveReq,
    out: &mut Frames,
) -> Result<pb::AbilityBadgePageBoxActiveRsp> {
    let uid = i64::from(p.player.uid);
    let mut r = pb::AbilityBadgePageBoxActiveRsp {
        status: 12,
        page: q.page,
        box_id: q.box_id,
        items: vec![],
    };
    let Some(page) = RULES.pages.get(&q.page) else {
        return Ok(r);
    };
    let Some(node) = page.boxes.get(&q.box_id).filter(|n| !n.grant.is_empty()) else {
        return Ok(r);
    };
    let active = &s.pages[&q.page];
    if active.contains(&q.box_id) {
        r.status = 1;
        return Ok(r);
    }
    if !access(tx, uid, page).await? {
        r.status = 1390;
        return Ok(r);
    }
    if !node.adjacent.is_empty() && !node.adjacent.iter().any(|v| active.contains(v)) {
        r.status = 1392;
        return Ok(r);
    }
    s.observed(tx, uid, node.goals.clone()).await?;
    if !node.goals.iter().all(|&g| s.done(g)) {
        r.status = 1392;
        return Ok(r);
    }
    let (item, qty) = node.cost;
    // Use the payment read under the player lock to check legacy inventories.
    let mut permanent = Vec::new();
    for &(id, _) in &node.grant {
        if permanent_node_item(id)? {
            permanent.push(id);
        }
    }
    let keys: Vec<_> = std::iter::once(item)
        .chain(permanent.iter().copied())
        .map(i64::from)
        .collect();
    let mut stock = Trade::load(tx, uid, &keys).await?;
    if stock.balance(item) < qty {
        r.status = 13;
        return Ok(r);
    }
    stock
        .change(item, -qty)
        .map_err(|s| anyhow!("badge cost returned {s}"))?;
    let amount = stock
        .current(item)
        .cloned()
        .ok_or_else(|| anyhow!("missing badge payment stack"))?;
    let mut rewards = node.grant.clone();
    rewards.retain(|(id, _)| !permanent.contains(id) || stock.balance(*id) == 0);
    stock.save(tx, uid).await?;
    r.items = grant(tx, uid, &rewards, Some(amount), out).await?;
    unlock_node(tx, uid, node, out).await?;
    let mut boxes = s.pages[&q.page].clone();
    boxes.push(q.box_id);
    boxes.sort_unstable();
    save_page(tx, uid, q.page, boxes).await?;
    if (q.page, q.box_id) == (1, 31) {
        super::directory::learned(tx, p, out).await?;
        s.observed(tx, uid, RULES.materialized.iter().copied().collect())
            .await?;
        let achieves = RULES
            .materialized
            .iter()
            .filter(|id| RULES.goals[id].0 == 44)
            .map(|&id| pb::Achieve {
                achieve_id: id,
                count: s.counts.get(&id).copied().unwrap_or_default(),
            })
            .collect();
        out.push(native(
            1720,
            0,
            pb::AchieveNotice {
                status: 1,
                achieves,
            },
        ));
    }
    r.status = 1;
    Ok(r)
}
async fn page_reward(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &State,
    id: u32,
    out: &mut Frames,
) -> Result<pb::AbilityBadgePageRewardRsp> {
    let mut r = pb::AbilityBadgePageRewardRsp {
        status: 12,
        page: id,
        items: vec![],
    };
    let Some(page) = RULES.pages.get(&id) else {
        return Ok(r);
    };
    r.status = if s.rewarded.contains(&id) {
        1393
    } else if !access(tx, uid, page).await? {
        1390
    } else if s.pages[&id]
        .iter()
        .collect::<Set<_>>()
        .iter()
        .filter(|i| page.boxes.contains_key(**i))
        .count()
        < page.minimum
    {
        1394
    } else if !page.grants_tickets {
        12
    } else if mark(tx, uid, "badge_page", id).await? {
        r.items = grant(tx, uid, &[(110, 10)], None, out).await?;
        1
    } else {
        1393
    };
    Ok(r)
}
async fn claim(
    tx: &mut Tx<'_>,
    uid: i64,
    s: &mut State,
    ids: &[u32],
    out: &mut Frames,
) -> Result<pb::AbilityBadgeAchieveRewardRsp> {
    let mut r = pb::AbilityBadgeAchieveRewardRsp {
        status: 3,
        ..Default::default()
    };
    if ids.is_empty() {
        return Ok(r);
    }
    let mut seen = Set::new();
    let mut wanted = Vec::new();
    for &id in ids.iter().filter(|id| seen.insert(**id)) {
        let Some(page) = RULES.pages.values().find(|p| p.claims.contains(&id)) else {
            r.status = 12;
            return Ok(r);
        };
        wanted.push((id, page));
    }
    if wanted.iter().all(|(id, _)| s.claimed.contains(id)) {
        r.status = 1396;
        return Ok(r);
    }
    s.observed(tx, uid, wanted.iter().map(|r| r.0).collect())
        .await?;
    let mut rewards: Vec<(u32, i64)> = Vec::new();
    for (id, page) in wanted {
        if s.claimed.contains(&id) || !s.done(id) || !access(tx, uid, page).await? {
            continue;
        }
        if mark(tx, uid, "badge_achieve", id).await? {
            r.achieve_ids.push(id);
            if let Some((_, qty)) = rewards.iter_mut().find(|r| r.0 == page.item) {
                *qty += 1;
            } else {
                rewards.push((page.item, 1));
            }
        }
    }
    r.status = if rewards.is_empty() {
        1395
    } else {
        r.items = grant(tx, uid, &rewards, None, out).await?;
        1
    };
    Ok(r)
}
pub(super) async fn handle(pool: &PgPool, p: &Peer, req: &Packet) -> Result<bool> {
    let uid = i64::from(p.player.uid);
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT uid FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
        .bind(uid)
        .bind(p.player.epoch)
        .fetch_one(&mut *tx)
        .await?;
    if req.msg_id == 1613 {
        return ability::upgrade(tx, p, req).await;
    }
    let mut s = State::load(&mut tx, uid).await?;
    let mut out = vec![];
    let id = req.packet_id;
    let reply = match req.msg_id {
        1631 => {
            let q = pb::AbilityBadgeListReq::decode(req.body.clone())?;
            s.observed(&mut tx, uid, RULES.materialized.iter().copied().collect())
                .await?;
            native(1632, id, s.list(q.scene_id))
        }
        1633 => native(
            1634,
            id,
            activate(
                &mut tx,
                p,
                &mut s,
                pb::AbilityBadgePageBoxActiveReq::decode(req.body.clone())?,
                &mut out,
            )
            .await?,
        ),
        1635 => native(
            1636,
            id,
            page_reward(
                &mut tx,
                uid,
                &s,
                pb::AbilityBadgePageRewardReq::decode(req.body.clone())?.page,
                &mut out,
            )
            .await?,
        ),
        1637 => native(
            1638,
            id,
            claim(
                &mut tx,
                uid,
                &mut s,
                &pb::AbilityBadgeAchieveRewardReq::decode(req.body.clone())?.achieve_ids,
                &mut out,
            )
            .await?,
        ),
        _ => return Ok(false),
    };
    tx.commit().await?;
    let (mut before, after): (Frames, Frames) = out.into_iter().partition(|f| f.0 == 1718);
    before.push(reply);
    before.extend(after);
    send(p, before)?;
    Ok(true)
}
