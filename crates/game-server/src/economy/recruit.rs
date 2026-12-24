use super::{catalog, decode, grants::delta, invalid, starter_version, Frames, Tx, OK};
use crate::proto::{
    item_info::Item, Character, GachaInfo, GachaListReq, GachaListRsp, GachaRecordReq,
    GachaRecordRsp, GachaReq, GachaRsp, ItemDetail, ItemInfo, PackNotice, PlayerGachaRecord,
    PlayerMainDataRsp, PosterInstance,
};
use prost::Message;
use rand::{rngs::OsRng, Rng};
use serde_json::Value;
use sqlx::PgPool;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::OnceLock,
};

use super::banners::{self, Banner, Edition};
mod unlock;
type Map<T> = BTreeMap<u32, T>;

pub(super) struct Recruitment {
    bonuses: BTreeMap<String, Vec<(u32, i64)>>,
    repeat_items: Map<u32>,
    roster: Map<Character>,
    stack_ids: Vec<i64>,
}
static RULES: OnceLock<Recruitment> = OnceLock::new();
pub(super) fn starter_roster() -> Result<impl Iterator<Item = u32>, sqlx::Error> {
    Ok(RULES
        .get()
        .ok_or_else(|| invalid("missing starter roster"))?
        .roster
        .keys()
        .copied())
}

pub(super) fn load(path: &Path, config: &Value) -> Result<(), sqlx::Error> {
    let load = |name: &str| -> Result<Value, sqlx::Error> {
        serde_json::from_slice(&std::fs::read(path.join("data").join(name))?)
            .map_err(|_| invalid("invalid recruitment catalog"))
    };
    let chars = super::explorer::characters(load("Character.json")?)?;
    let mut stack_ids = BTreeSet::from([107]);
    let mut repeat_items = Map::new();
    for c in chars["character"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing Character.character"))?
    {
        if let (Some(id), Some(fragment)) = (c["i_d"].as_u64(), c["repeat_item_i_d"].as_u64()) {
            repeat_items.insert(id as u32, fragment as u32);
            stack_ids.insert(fragment as u32);
        }
    }
    let mut bonuses = BTreeMap::new();
    for r in config["config"]["datas"]
        .as_array()
        .ok_or_else(|| invalid("missing recruitment bonuses"))?
    {
        let Some(key) = r["key"].as_str() else {
            continue;
        };
        if !key.starts_with("Gacha_") || !key.ends_with("_Reward") {
            continue;
        }
        let mut pairs = Vec::new();
        for value in r["values"]
            .as_array()
            .ok_or_else(|| invalid("missing duplicate rewards"))?
        {
            let (id, n) = value
                .as_str()
                .and_then(|s| s.split_once(':'))
                .ok_or_else(|| invalid("bad duplicate reward"))?;
            let id = id.parse::<u32>().map_err(|_| invalid("bad reward ID"))?;
            let n = n
                .parse::<i64>()
                .map_err(|_| invalid("bad reward quantity"))?;
            if n <= 0 {
                return Err(invalid("invalid duplicate reward quantity"));
            }
            stack_ids.insert(id);
            pairs.push((id, n));
        }
        bonuses.insert(key.to_owned(), pairs);
    }
    let mut roster = Map::new();
    for c in PlayerMainDataRsp::decode(include_bytes!("../../content/starter-main.pb").as_slice())
        .map_err(|_| invalid("bad starter roster"))?
        .characters
    {
        roster.insert(c.character_id, c);
    }
    RULES
        .set(Recruitment {
            bonuses,
            repeat_items,
            roster,
            stack_ids: stack_ids.into_iter().map(i64::from).collect(),
        })
        .map_err(|_| invalid("recruitment catalog already loaded"))
}

struct Inventory<'a> {
    cfg: &'a catalog::Catalog,
    balances: Map<ItemDetail>,
    dirty: BTreeSet<u32>,
    posters: Vec<ItemDetail>,
    notices: Vec<ItemDetail>,
    owned: BTreeSet<u32>,
    new_owned: BTreeSet<u32>,
    high: i64,
    roster: Map<Character>,
}
impl Inventory<'_> {
    fn change(&mut self, id: u32, amount: i64) -> Result<ItemInfo, i32> {
        let t = self.cfg.items.get(&id).ok_or(12)?;
        let it = self
            .balances
            .entry(id)
            .or_insert_with(|| delta(id, 0, t.tag, t.quality));
        let info = it.main_item.as_mut().ok_or(12)?;
        let Some(Item::BaseItem(base)) = info.item.as_mut() else {
            return Err(12);
        };
        let value = base.num.checked_add(amount).ok_or(1350)?;
        if value < 0 {
            return Err(13);
        }
        if value > i64::from(u32::MAX) {
            return Err(1350);
        }
        base.num = value;
        self.dirty.insert(id);
        let mut result = info.clone();
        if let Some(Item::BaseItem(b)) = result.item.as_mut() {
            b.num = amount;
        }
        Ok(result)
    }
    fn award(&mut self, rules: &Recruitment, id: u32, random: bool) -> Result<ItemDetail, i32> {
        let t = self.cfg.items.get(&id).ok_or(12)?;
        let (tag, q) = (t.tag, t.quality);
        let mut result = ItemDetail {
            extra_quality: q,
            ..Default::default()
        };
        let mut info = ItemInfo {
            item_id: id,
            item_tag: tag,
            ..Default::default()
        };
        let mut extras = Vec::new();
        let mut converted = Vec::new();
        if tag == 5 {
            let instance = super::equipment::next_id(&mut self.high)?;
            info.item = Some(Item::Poster(PosterInstance {
                poster_id: id,
                instance_id: instance,
                star: 1,
                ..Default::default()
            }));
            let fresh = self.owned.insert(id);
            info.is_new = !random || fresh;
            self.new_owned.insert(id);
            result.main_item = Some(info.clone());
            self.posters.push(result.clone());
            self.notices.push(result.clone());
            if random && !info.is_new {
                extras.extend_from_slice(
                    rules
                        .bonuses
                        .get(&format!("Gacha_Poster_Quality{q}_Reward"))
                        .ok_or(12)?,
                );
            }
            if random && (q == 3 || q == 4) {
                extras.push((107, if q == 3 { 50 } else { 500 }));
            }
        } else if tag == 7 {
            let c = self.roster.get(&id).ok_or(12)?;
            let full = c.star >= 5;
            info.item = Some(Item::Character(c.clone()));
            if !full {
                converted.push((
                    *rules.repeat_items.get(&id).ok_or(12)?,
                    if q == 3 || q == 4 { 3 } else { 1 },
                ));
            }
            if q == 3 || q == 4 {
                let key = if full {
                    format!("Gacha_Character_FullStarQuality{q}_Reward")
                } else {
                    format!("Gacha_Character_Quality{q}_Reward")
                };
                let rewards = rules.bonuses.get(&key).ok_or(12)?;
                if full {
                    converted.extend_from_slice(rewards)
                } else {
                    extras.extend_from_slice(rewards)
                }
                if random {
                    extras.push((107, if q == 3 { 500 } else { 1500 }));
                }
            }
        } else {
            return Err(12);
        }
        result.main_item = Some(info);
        for (item, n) in converted {
            result.transformed_item.push(self.change(item, n)?);
        }
        for (item, n) in extras {
            result.extras.push(self.change(item, n)?);
        }
        Ok(result)
    }
}

fn info(b: &Banner, total: i64, misses: i32, picked: bool) -> GachaInfo {
    GachaInfo {
        gacha_id: b.id,
        gacha_times: total as u32,
        guarantee: (b.pity - misses).max(1) as u32,
        has_full_pick: picked,
        ..Default::default()
    }
}
type State = (i64, i32, i32, bool);
/// Character gift boxes return fragments for repeated copies even at full star.
/// Their grants share the player's transaction, but never advance recruit history or pity.
pub(super) async fn gift_characters(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    quantity: i64,
    box_gift: bool,
) -> Result<Result<(Vec<ItemDetail>, Vec<ItemDetail>), i32>, sqlx::Error> {
    // Generic codes, recruit boxes and the all-characters preset never mint
    // an optional explorer. Only claim_explorer can issue its blueprint.
    if id == crate::profile::roster::EXPLORER {
        return Ok(Err(12));
    }
    deliver_characters(tx, uid, id, quantity, box_gift).await
}

pub(super) async fn claim_explorer(
    tx: &mut Tx<'_>,
    uid: i64,
) -> Result<Result<(Vec<ItemDetail>, Vec<ItemDetail>), i32>, sqlx::Error> {
    deliver_characters(tx, uid, crate::profile::roster::EXPLORER, 1, false).await
}

async fn deliver_characters(
    tx: &mut Tx<'_>,
    uid: i64,
    id: u32,
    quantity: i64,
    box_gift: bool,
) -> Result<Result<(Vec<ItemDetail>, Vec<ItemDetail>), i32>, sqlx::Error> {
    let rules = RULES
        .get()
        .ok_or_else(|| invalid("recruitment catalog not loaded"))?;
    let cfg = catalog::get()?;
    let Some(item) = cfg.items.get(&id).filter(|v| v.tag == 7) else {
        return Ok(Err(12));
    };
    let Some(&fragment) = rules.repeat_items.get(&id) else {
        return Ok(Err(12));
    };
    let fresh: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_econ_roots r JOIN of_native_players p USING(uid) WHERE uid=$1 AND version=$2 AND p.main_snapshot IS NULL)",
    )
    .bind(uid)
    .bind(starter_version()?)
    .fetch_one(&mut **tx)
    .await?;
    let row: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=$2",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?;
    let mut roster = Map::new();
    if let Some(c) = row
        .as_deref()
        .map(decode)
        .transpose()?
        .or_else(|| fresh.then(|| rules.roster.get(&id).cloned()).flatten())
    {
        if id == crate::profile::roster::EXPLORER {
            return Ok(Err(891));
        }
        roster.insert(id, c);
    }
    let high = super::settle::instance_high(tx, uid).await?;
    let raw:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)").bind(uid).bind(&rules.stack_ids).fetch_all(&mut **tx).await?;
    let mut balances = Map::new();
    for (k, raw) in raw {
        balances.insert(k as u32, decode(&raw)?);
    }
    let mut bag = Inventory {
        cfg,
        balances,
        dirty: BTreeSet::new(),
        posters: vec![],
        notices: vec![],
        owned: BTreeSet::new(),
        new_owned: BTreeSet::new(),
        high,
        roster,
    };
    let mut receipts = Vec::new();
    let mut bytes = 0usize;
    for _ in 0..quantity {
        let d = if !box_gift && bag.roster.contains_key(&id) {
            match bag.award(rules, id, false) {
                Ok(d) => d,
                Err(s) => return Ok(Err(s)),
            }
        } else if let Some(role) = bag.roster.get(&id).cloned() {
            let changed =
                match bag.change(fragment, if matches!(item.quality, 3 | 4) { 3 } else { 1 }) {
                    Ok(d) => d,
                    Err(s) => return Ok(Err(s)),
                };
            ItemDetail {
                extra_quality: item.quality,
                main_item: Some(ItemInfo {
                    item_id: id,
                    item_tag: 7,
                    item: Some(Item::Character(role.clone())),
                    ..Default::default()
                }),
                transformed_item: vec![changed],
                ..Default::default()
            }
        } else {
            match unlock::grant(tx, uid, rules, &mut bag, id, false).await? {
                Ok(d) => d,
                Err(s) => return Ok(Err(s)),
            }
        };
        let n = d.encoded_len();
        bytes += 1 + prost::length_delimiter_len(n) + n;
        if bytes > crate::wire::MAX_BODY {
            return Ok(Err(1350));
        }
        receipts.push(d);
    }
    if high != bag.high {
        sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,EXCLUDED.high)").bind(uid).bind(bag.high).execute(&mut **tx).await?;
    }
    let mut keys = Vec::new();
    let mut payloads = Vec::new();
    for key in bag.dirty {
        let total = &bag.balances[&key];
        bag.new_owned.insert(key);
        keys.push(i64::from(key));
        payloads.push(total.encode_to_vec());
        bag.notices.push(total.clone());
    }
    if !keys.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) SELECT $1,false,* FROM unnest($2::bigint[],$3::bytea[]) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload")
            .bind(uid).bind(keys).bind(payloads).execute(&mut **tx).await?;
    }
    if !bag.new_owned.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING")
            .bind(uid).bind(bag.new_owned.into_iter().map(i64::from).collect::<Vec<_>>()).execute(&mut **tx).await?;
    }
    Ok(Ok((receipts, bag.notices)))
}
async fn states(tx: &mut Tx<'_>, uid: i64) -> Result<BTreeMap<i64, State>, sqlx::Error> {
    let rows: Vec<(i64, i64, i32, i32, bool)> = sqlx::query_as(
        "SELECT pool,pulls,misses,sr_misses,picked FROM of_native_econ_recruit WHERE uid=$1",
    )
    .bind(uid)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(k, n, m, s, p)| (k, (n, m, s, p)))
        .collect())
}
fn failed_pick(packet: u32, status: i32) -> Frames {
    vec![(
        1448,
        packet,
        crate::proto::GachaFullPickRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec(),
    )]
}
fn failed(packet: u32, status: i32) -> Frames {
    vec![(
        1446,
        packet,
        GachaRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec(),
    )]
}
fn choice_info(
    key: u32,
    selected: u32,
    b: Option<&Banner>,
    states: &BTreeMap<i64, State>,
) -> GachaInfo {
    GachaInfo {
        gacha_id: key,
        choose_pool_id: selected,
        gacha_times: states.get(&i64::from(key)).map_or(0, |s| s.0 as u32),
        guarantee: b.map_or(0, |b| {
            (b.pity - states.get(&b.ledger).map_or(0, |s| s.1)).max(1) as u32
        }),
        ..Default::default()
    }
}
pub async fn recruit(
    pool: &PgPool,
    uid: i64,
    session: &str,
    msg: u32,
    packet: u32,
    body: &[u8],
    resource: &str,
    client: &str,
    scene: Option<u32>,
) -> Result<Option<Frames>, sqlx::Error> {
    if !matches!(msg, 1443 | 1445 | 1447 | 1449 | 2207 | 4543) {
        return Ok(None);
    }
    let catalog = banners::get()?;
    let edition = Edition::source(resource, client);
    let groups = catalog.groups(edition);
    let mut tx = pool.begin().await?;
    if matches!(msg, 1443 | 1449) {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
    }
    let epoch = session
        .parse::<i64>()
        .map_err(|_| invalid("invalid native session epoch"))?;
    let operation = if matches!(msg, 1445 | 1447 | 2207 | 4543) {
        super::operation_session(&mut tx, uid, epoch).await?
    } else {
        epoch
    };
    let stats = states(&mut tx, uid).await?;
    if msg == 2207 {
        let n = stats.get(&4000).map_or(0, |s| s.0);
        let output = super::fashion::select(
            &mut tx,
            uid,
            edition,
            n,
            packet,
            body,
            scene.is_some() && catalog.find(edition, 4000).is_some(),
        )
        .await?;
        tx.commit().await?;
        return Ok(Some(output));
    }
    let selected_rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT banner,selected FROM of_native_econ_choices WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut *tx)
            .await?;
    let selected: Map<u32> = selected_rows
        .into_iter()
        .map(|(k, v)| (k as u32, v as u32))
        .collect();
    let resolve_choice = |key: u32| {
        selected.get(&key).and_then(|id| {
            catalog
                .choices
                .get(&key)
                .filter(|allowed| allowed.contains(id))
                .and_then(|_| catalog.find(edition, *id))
        })
    };
    if msg == 1443 {
        let _: GachaListReq = decode(body)?;
        let mut gachas: Vec<_> = catalog
            .all(edition)
            .map(|b| {
                let (n, m, _, p) = stats.get(&b.ledger).copied().unwrap_or_default();
                info(b, n, m, p)
            })
            .collect();
        if let Some(f) = gachas.iter_mut().find(|g| g.gacha_id == 4000) {
            *f = super::fashion::list(&mut tx, uid, edition, i64::from(f.gacha_times)).await?;
        }
        if !edition.steam() {
            for (&key, choices) in &catalog.choices {
                if choices
                    .iter()
                    .any(|id| catalog.find(edition, *id).is_some())
                {
                    let b = resolve_choice(key);
                    gachas.push(choice_info(key, b.map_or(0, |b| b.id), b, &stats));
                }
            }
        }
        tx.commit().await?;
        return Ok(Some(vec![(
            1444,
            packet,
            GachaListRsp { status: OK, gachas }.encode_to_vec(),
        )]));
    }
    if msg == 4543 {
        let q: crate::proto::ChooseGachaReq = decode(body)?;
        let mut out = crate::proto::ChooseGachaRsp {
            status: 3,
            ..Default::default()
        };
        if !edition.steam()
            && catalog
                .choices
                .get(&q.gacha_id)
                .is_some_and(|c| c.contains(&q.choose_gacha_pool))
            && catalog.find(edition, q.choose_gacha_pool).is_some()
        {
            sqlx::query("INSERT INTO of_native_econ_choices VALUES($1,$2,$3) ON CONFLICT(uid,banner) DO UPDATE SET selected=EXCLUDED.selected").bind(uid).bind(i64::from(q.gacha_id)).bind(i64::from(q.choose_gacha_pool)).execute(&mut *tx).await?;
            out.status = OK;
            out.gacha_id = q.gacha_id;
            out.choose_gacha_pool = q.choose_gacha_pool;
        }
        tx.commit().await?;
        return Ok(Some(vec![(4544, packet, out.encode_to_vec())]));
    }
    if msg == 1449 {
        let q: GachaRecordReq = decode(body)?;
        let mut out = GachaRecordRsp {
            status: 3,
            ..Default::default()
        };
        let ledger = catalog.history_ledger(edition, q.gacha_id);
        if let Some(key) = ledger.filter(|_| q.page > 0) {
            let n = stats.get(&key).map_or(0, |s| s.0);
            let rows:Vec<(i64,i64)>=sqlx::query_as("SELECT item,at FROM of_native_econ_recruit_log WHERE uid=$1 AND pool=$2 ORDER BY seq DESC LIMIT 5 OFFSET $3").bind(uid).bind(key).bind(i64::from(q.page-1)*5).fetch_all(&mut *tx).await?;
            out = GachaRecordRsp {
                status: OK,
                gacha_id: q.gacha_id,
                page: q.page,
                total_page: ((n + 4) / 5) as u32,
                records: rows
                    .into_iter()
                    .map(|(id, at)| PlayerGachaRecord {
                        gacha_id: q.gacha_id,
                        item_id: id as u32,
                        gacha_time: at,
                    })
                    .collect(),
            };
        }
        tx.commit().await?;
        return Ok(Some(vec![(1450, packet, out.encode_to_vec())]));
    }
    let pick = msg == 1447;
    let (wire, single, picked_id) = if pick {
        let q: crate::proto::GachaFullPickReq = decode(body)?;
        (q.gacha_id, true, Some(q.item_id))
    } else {
        let q: GachaReq = decode(body)?;
        (q.gacha_id, q.is_single, None)
    };
    let reject = |code| {
        if pick {
            failed_pick(packet, code)
        } else {
            failed(packet, code)
        }
    };
    if scene.is_none() && !pick {
        return Ok(Some(reject(3)));
    }
    let lesson = !pick
        && scene == Some(9999)
        && wire == 2000
        && single
        && crate::story::pending_recruit(&mut tx, uid).await?;
    if !pick && packet != 0 {
        let receipt:Option<(Vec<u8>,bool)>=sqlx::query_as("SELECT reply,tutorial FROM of_native_econ_recruit_receipts WHERE uid=$1 AND epoch=$2 AND packet=$3 AND pool=$4 AND single=$5")
            .bind(uid).bind(operation).bind(i64::from(packet)).bind(i64::from(wire)).bind(single).fetch_optional(&mut *tx).await?;
        if let Some((bytes, prior_lesson)) = receipt {
            if !lesson || prior_lesson {
                tx.commit().await?;
                return Ok(Some(vec![(1446, packet, bytes)]));
            }
        }
    }
    let choice = !edition.steam() && catalog.choices.contains_key(&wire);
    let b = if lesson {
        Some(&catalog.tutorial)
    } else if choice && !pick {
        resolve_choice(wire)
    } else {
        catalog.find(edition, wire)
    };
    let Some(b) = b else {
        return Ok(Some(reject(3)));
    };
    let ledger = b.ledger;
    let (n, mut misses, mut sr, picked) = stats.get(&ledger).copied().unwrap_or_default();
    if b.id == 4000 && !pick {
        let frames =
            super::fashion::draw(&mut tx, uid, operation, packet, b, edition, n, single).await?;
        tx.commit().await?;
        return Ok(Some(frames));
    }
    if let Some(id) = picked_id {
        if !groups.get(&b.pick).is_some_and(|set| set.contains(&id)) {
            return Ok(Some(reject(3)));
        }
        if picked {
            return Ok(Some(reject(207)));
        }
        if n < b.threshold {
            return Ok(Some(reject(3)));
        }
    }
    let rules = RULES
        .get()
        .ok_or_else(|| invalid("recruitment catalog not loaded"))?;
    let cfg = catalog::get()?;
    let (starter_bag,starter_roster): (bool,bool) = sqlx::query_as(
        "SELECT coalesce(r.version=$2,false),coalesce(r.version=$2,false) AND p.main_snapshot IS NULL FROM of_native_players p LEFT JOIN of_native_econ_roots r USING(uid) WHERE uid=$1",
    )
    .bind(uid)
    .bind(starter_version()?)
    .fetch_one(&mut *tx)
    .await?;
    let mut roster = if starter_roster {
        rules.roster.clone()
    } else {
        Map::new()
    };
    let overrides: Vec<(i64, Vec<u8>)> =
        sqlx::query_as("SELECT character_id,payload FROM of_native_econ_characters WHERE uid=$1")
            .bind(uid)
            .fetch_all(&mut *tx)
            .await?;
    for (id, raw) in overrides {
        roster.insert(id as u32, decode(&raw)?);
    }
    // Validate the entire draw table before consuming a ticket or choosing a result.
    let candidates: Vec<u32> = if lesson {
        vec![102001]
    } else if let Some(id) = picked_id {
        vec![id]
    } else {
        b.cards.iter().copied().collect()
    };
    if candidates.iter().any(|id| {
        cfg.items.get(id).is_none_or(|t| {
            !matches!(t.tag, 5 | 7) || (t.tag == 7 && !rules.roster.contains_key(id))
        })
    }) {
        return Ok(Some(reject(12)));
    }
    let (count, ticket, price) = b.methods[usize::from(!single)];
    if !pick && (!matches!(count, 1 | 10) || price < 1 || b.cap > 0 && n + count > b.cap) {
        return Ok(Some(reject(3)));
    }
    let mut stack_ids = rules.stack_ids.clone();
    stack_ids.push(i64::from(ticket));
    let raw:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)")
        .bind(uid).bind(&stack_ids).fetch_all(&mut *tx).await?;
    let mut balances = Map::new();
    for (id, bytes) in raw {
        balances.insert(id as u32, decode(&bytes)?);
    }
    let owned: Vec<i64> = sqlx::query_scalar("SELECT item FROM of_native_econ_owned WHERE uid=$1")
        .bind(uid)
        .fetch_all(&mut *tx)
        .await?;
    let high = super::settle::instance_high(&mut tx, uid).await?;
    let mut owned: BTreeSet<_> = owned.into_iter().map(|x| x as u32).collect();
    if starter_bag {
        if let Some(items) = super::seed::starter_instances() {
            owned.extend(
                items
                    .filter_map(|d| d.main_item.as_ref())
                    .filter(|m| matches!(m.item.as_ref(), Some(Item::Poster(_))))
                    .map(|m| m.item_id),
            );
        }
    }
    let mut bag = Inventory {
        cfg,
        balances,
        dirty: BTreeSet::new(),
        posters: Vec::new(),
        notices: Vec::new(),
        owned,
        new_owned: BTreeSet::new(),
        high,
        roster,
    };
    if !pick {
        if let Err(code) = bag.change(ticket, -price) {
            return Ok(Some(reject(code)));
        }
    }
    let mut draws = Vec::new();
    let mut ids = Vec::new();
    let mut sequence = Vec::new();
    for step in 1..=if pick { 1 } else { count } {
        let select = |g: u32| {
            let set = &groups[&g];
            set[OsRng.gen_range(0..set.len())]
        };
        let mut id = if let Some(id) = picked_id {
            id
        } else if lesson {
            misses = misses.saturating_add(1);
            102001
        } else {
            let mut roll = OsRng.gen_range(0..10000);
            let group = if misses.saturating_add(1) >= b.pity {
                b.guarantee
            } else {
                b.weights
                    .iter()
                    .find_map(|&(g, w)| {
                        if roll < w {
                            Some(g)
                        } else {
                            roll -= w;
                            None
                        }
                    })
                    .ok_or_else(|| invalid("invalid draw weights"))?
            };
            misses = if group == b.guarantee { 0 } else { misses + 1 };
            select(group)
        };
        let is_sr = |id| {
            cfg.items
                .get(&id)
                .is_some_and(|t| t.tag == 7 && t.quality >= 3)
        };
        if b.sr > 0 && !pick {
            if !lesson && sr.saturating_add(1) >= b.sr && !is_sr(id) {
                // The original SR guarantee uses the national #300 roster even on Steam.
                let set = &catalog.groups[&300];
                id = set[OsRng.gen_range(0..set.len())];
            }
            sr = if is_sr(id) { 0 } else { sr + 1 };
        }
        let result = if cfg.items[&id].tag == 7 && !bag.roster.contains_key(&id) {
            unlock::grant(&mut tx, uid, rules, &mut bag, id, !pick).await?
        } else {
            bag.award(rules, id, !pick)
        };
        match result {
            Ok(item) => draws.push(item),
            Err(code) => return Ok(Some(reject(code))),
        }
        ids.push(i64::from(id));
        sequence.push(n + step);
    }
    let mut pack = PackNotice {
        status: OK,
        items: std::mem::take(&mut bag.notices),
        ..Default::default()
    };
    let mut item_keys = Vec::new();
    let mut kinds = Vec::new();
    let mut payloads = Vec::new();
    for p in &bag.posters {
        let Some(Item::Poster(v)) = p.main_item.as_ref().and_then(|m| m.item.as_ref()) else {
            return Err(invalid("invalid projected poster"));
        };
        item_keys.push(i64::from(v.instance_id));
        kinds.push(true);
        payloads.push(p.encode_to_vec());
    }
    for id in bag.dirty {
        let it = &bag.balances[&id];
        if let Some(item) = super::seed::positive(it) {
            bag.new_owned.insert(item);
        }
        item_keys.push(i64::from(id));
        kinds.push(false);
        payloads.push(it.encode_to_vec());
        pack.items.push(it.clone());
    }
    sqlx::query("INSERT INTO of_native_econ_items(uid,item_key,instance,payload) SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[])
        ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload").bind(uid).bind(item_keys).bind(kinds).bind(payloads).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING",
    )
    .bind(uid)
    .bind(bag.new_owned.into_iter().map(i64::from).collect::<Vec<_>>())
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,EXCLUDED.high)")
        .bind(uid).bind(bag.high).execute(&mut *tx).await?;
    let mut frames = vec![(1400, 0, pack.encode_to_vec())];
    if let Some(id) = picked_id {
        sqlx::query(
            "UPDATE of_native_econ_recruit SET picked=true,picked_item=$3 WHERE uid=$1 AND pool=$2",
        )
        .bind(uid)
        .bind(ledger)
        .bind(i64::from(id))
        .execute(&mut *tx)
        .await?;
        frames.push((
            1448,
            packet,
            crate::proto::GachaFullPickRsp {
                status: OK,
                item: draws,
            }
            .encode_to_vec(),
        ));
    } else {
        sqlx::query("INSERT INTO of_native_econ_recruit(uid,pool,pulls,misses,sr_misses,picked) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(uid,pool) DO UPDATE SET pulls=EXCLUDED.pulls,misses=EXCLUDED.misses,sr_misses=EXCLUDED.sr_misses")
            .bind(uid).bind(ledger).bind(n+count).bind(misses).bind(sr).bind(picked).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO of_native_econ_recruit_log(uid,pool,seq,item,at,detail,source_origin) SELECT $1,$2,s,id,floor(extract(epoch FROM transaction_timestamp()))::bigint,p,$6 FROM unnest($3::bigint[],$4::bigint[],$5::bytea[]) v(s,id,p)")
            .bind(uid).bind(ledger).bind(sequence).bind(ids).bind(draws.iter().map(Message::encode_to_vec).collect::<Vec<_>>()).bind(if lesson{"tutorial"}else{"draw"}).execute(&mut *tx).await?;
        let current = if choice {
            let mut stats = stats;
            stats.insert(ledger, (n + count, misses, sr, picked));
            choice_info(wire, b.id, Some(b), &stats)
        } else if lesson {
            GachaInfo {
                gacha_id: 2000,
                gacha_times: (n + count) as u32,
                guarantee: (70 - misses).max(0) as u32,
                ..Default::default()
            }
        } else {
            info(b, n + count, misses, picked)
        };
        let bytes = GachaRsp {
            status: OK,
            items: draws,
            info: Some(current),
        }
        .encode_to_vec();
        if packet != 0 {
            sqlx::query("INSERT INTO of_native_econ_recruit_receipts(uid,epoch,packet,pool,single,reply,tutorial) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(uid,epoch,packet,pool,single) DO UPDATE SET reply=EXCLUDED.reply,tutorial=EXCLUDED.tutorial")
                .bind(uid).bind(operation).bind(i64::from(packet)).bind(i64::from(wire)).bind(single).bind(&bytes).bind(lesson).execute(&mut *tx).await?;
        }
        if lesson {
            let finished = crate::story::finish_recruit(&mut tx, uid).await?;
            frames.push((1718, 0, finished.encode_to_vec()));
        }
        frames.push((1446, packet, bytes));
    }
    tx.commit().await?;
    Ok(Some(frames))
}
