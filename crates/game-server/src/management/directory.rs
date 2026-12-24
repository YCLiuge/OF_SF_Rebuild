use super::{actions, Fault};
use crate::{economy, network, proto as pb};
use pb::item_info::Item;
use prost::Message;
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::{
    collections::BTreeMap,
    sync::LazyLock,
};

type Reward = (u32, String, String, u32, u32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RewardUse {
    Mail,
    Inventory,
    Code,
}

impl RewardUse {
    pub(super) fn maximum(self, row: &Reward) -> u32 {
        match self {
            // The catalog shares its bulk tier with direct inventory grants.
            // Leave disabled items, outfits and individually allocated items at 0/1/20.
            Self::Mail if row.3 == 1_000_000 => u32::MAX,
            Self::Mail | Self::Inventory => row.3,
            Self::Code => row.4,
        }
    }
}
// Sorted from the original realm_reward_catalog.catalog(), including the original
// localized operator labels, groups, per-channel eligibility and per-item limits.
static REWARDS: LazyLock<Vec<Reward>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../content/manager-rewards.json"))
        .expect("invalid bundled reward catalogue")
});

#[derive(Default)]
struct RewardChannel {
    all: Vec<usize>,
    groups: BTreeMap<&'static str, Vec<usize>>,
}

struct RewardIndex {
    mail: RewardChannel,
    codes: RewardChannel,
    names: Vec<String>,
}

static REWARD_INDEX: LazyLock<RewardIndex> = LazyLock::new(|| {
    let mut mail = RewardChannel::default();
    let mut codes = RewardChannel::default();
    let mut names = Vec::with_capacity(REWARDS.len());
    for (index, (_, name, group, mail_max, code_max)) in REWARDS.iter().enumerate() {
        names.push(crate::accounts::case_fold(name.chars()));
        for (channel, maximum) in [(&mut mail, mail_max), (&mut codes, code_max)] {
            if *maximum != 0 {
                channel.all.push(index);
                channel.groups.entry(group.as_str()).or_default().push(index);
            }
        }
    }
    RewardIndex { mail, codes, names }
});
pub(super) fn lookup(id: u32) -> Option<&'static Reward> {
    REWARDS
        .binary_search_by_key(&id, |r| r.0)
        .ok()
        .map(|i| &REWARDS[i])
}

pub(super) async fn change(db: &PgPool, actor: &str, op: &str, v: &Value) -> Result<Value, Fault> {
    let deletion = op == "accounts.delete";
    actions::only(
        v,
        if deletion {
            &["username", "account_ref", "confirm_username"]
        } else {
            &["account_ref", "nickname", "level", "world_level"]
        },
    )?;
    let slot = actions::text(v, "account_ref", 64)?;
    let selection: Option<(i64, String)> =
        sqlx::query_as("SELECT uid,username FROM of_native_players WHERE slot=$1")
            .bind(slot)
            .fetch_optional(db)
            .await?;
    let (uid, user) = selection.ok_or(Fault(404, "not_found"))?;
    let nickname = v
        .get("nickname")
        .map(|s| s.as_str().map(str::trim).ok_or(Fault::bad()))
        .transpose()?;
    let key = nickname
        .map(crate::accounts::name_key)
        .transpose()
        .map_err(|_| Fault::bad())?;
    let integer = |key: &str, min: i64, max: i64| {
        v.get(key)
            .map(|x| {
                x.as_i64()
                    .filter(|n| (min..=max).contains(n))
                    .map(|n| n as i32)
                    .ok_or(Fault::bad())
            })
            .transpose()
    };
    let level = integer("level", 1, 100)?;
    let world = integer("world_level", 0, 5)?;
    if deletion {
        if actions::text(v, "username", 40)? != user
            || actions::text(v, "confirm_username", 40)? != user
        {
            return Err(Fault(409, "confirmation_mismatch"));
        }
    } else if nickname.is_none() && level.is_none() && world.is_none() {
        return Err(Fault::bad());
    }
    let gate = network::acquire_owner(uid as u32)
        .await
        .map_err(|_| Fault(409, "state_busy"))?;
    let mut tx = db.begin().await?;
    let namespace=if deletion{"SELECT pg_advisory_xact_lock(0,3951)"}else{"SELECT pg_advisory_xact_lock_shared(0,3951)"};
    sqlx::query(namespace).execute(&mut *tx).await?;
    let locked:Option<(i64,i64)>=sqlx::query_as("SELECT epoch,last_join FROM of_native_players WHERE uid=$1 AND slot=$2 AND username=$3 FOR UPDATE")
        .bind(uid).bind(slot).bind(&user).fetch_optional(&mut *tx).await?;
    let (epoch, joined) = locked.ok_or(Fault(409, "config_changed"))?;
    let public_uid=crate::identities::public(uid as u32);
    if deletion {
        // The original keeps operator audit records independently of the selected account.
        sqlx::query("DELETE FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    } else {
        if joined == 0 && (level.is_some() || world.is_some()) {
            return Err(Fault::bad());
        }
        let result=sqlx::query("UPDATE of_native_players SET name=coalesce($2,name),name_key=coalesce($3,name_key),level=coalesce($4,level),
            world_selected=coalesce($5,world_selected),world_highest=greatest(world_highest,coalesce($5,0)),reservation_epoch=greatest(epoch,reservation_epoch)+1
            WHERE uid=$1").bind(uid).bind(nickname).bind(key).bind(level).bind(world).execute(&mut *tx).await;
        if result
            .as_ref()
            .err()
            .and_then(|e| e.as_database_error())
            .is_some_and(|e| e.is_unique_violation())
        {
            return Err(Fault(409, "nickname_taken"));
        }
        result?;
        sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1")
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }
    actions::audit(
        &mut tx,
        actor,
        op,
        Some(uid),
        if deletion { "deleted" } else { "changed" },
        "",
    )
    .await?;
    if deletion{crate::identities::commit(db,tx).await?;}else{tx.commit().await?;}
    let kicked = network::kick_through(uid as u32, epoch);
    drop(gate);
    if deletion {
        return Ok(
            json!({"deleted":true,"username":user,"account_ref":slot,"uid":public_uid,"had_character":joined!=0,"kicked_online":kicked}),
        );
    }
    let mut answer = detail(db, slot).await?;
    answer["kicked_online"] = json!(kicked);
    Ok(answer)
}
fn label(id: u32) -> String {
    lookup(id)
        .map(|r| r.1.clone())
        .unwrap_or_else(|| format!("物品 #{id}"))
}
struct EditableCharacter {
    uid: i64,
    epoch: i64,
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    _owner: Option<tokio::sync::OwnedMutexGuard<()>>,
}

async fn lock_character(db: &PgPool, slot: &str) -> Result<EditableCharacter, Fault> {
    let uid: i64 = sqlx::query_scalar("SELECT uid FROM of_native_players WHERE slot=$1")
        .bind(slot)
        .fetch_optional(db)
        .await?
        .ok_or(Fault(404, "not_found"))?;
    let _owner = network::acquire_owner(uid as u32)
        .await
        .map_err(|_| Fault(409, "state_busy"))?;
    let mut tx = db.begin().await?;
    let (epoch, joined): (i64, i64) = sqlx::query_as(
        "SELECT epoch,last_join FROM of_native_players WHERE uid=$1 AND slot=$2 FOR UPDATE",
    )
    .bind(uid)
    .bind(slot)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Fault(404, "not_found"))?;
    if joined == 0 {
        return Err(Fault(409, "character_not_created"));
    }
    Ok(EditableCharacter { uid, epoch, tx, _owner })
}

pub(super) async fn maximize_life(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["account_ref"])?;
    let slot = actions::text(v, "account_ref", 64)?;
    let EditableCharacter { uid, epoch, mut tx, _owner } = lock_character(db, slot).await?;
    let changed = economy::life::maximize_levels(&mut tx, uid).await?;
    let levels: Vec<_> = changed.iter().map(|b| json!({"life_type":b.life_type,"level":b.level})).collect();
    actions::audit(&mut tx, actor, "accounts.life.max", Some(uid), "ok", &json!({"levels":levels}).to_string()).await?;
    tx.commit().await?;
    let live = network::current_peer(uid as u32).filter(|p| p.player.epoch == epoch);
    let delivered = !changed.is_empty() && live.is_some_and(|peer| changed.iter().all(|&b| {
        let frame = pb::LifeLeveUpRsp { status: 1, life_base_info: Some(b) };
        peer.send(1390, 0, frame.encode_to_vec().into()).is_ok()
    }));
    Ok(json!({"changed":changed.len(),"levels":levels,"delivered_live":delivered}))
}

pub(super) async fn mutate(db: &PgPool, actor: &str, v: &Value) -> Result<Value, Fault> {
    let action = actions::text(v, "action", 24)?;
    let allowed: &[&str] = match action {
        "grant" => &["account_ref", "action", "items"],
        "set_count" => &["account_ref", "action", "item_id", "count"],
        "remove_item" => &["account_ref", "action", "item_id"],
        "remove_instance" => &["account_ref", "action", "instance_id"],
        _ => return Err(Fault::bad()),
    };
    actions::only(v, allowed)?;
    let slot = actions::text(v, "account_ref", 64)?;
    let EditableCharacter { uid, epoch, mut tx, _owner } = lock_character(db, slot).await?;
    let id = |name: &str| {
        v[name]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or(Fault::bad())
    };
    let mut frames = vec![];
    if action == "grant" {
        let items = super::codes::amounts(&json!({"rewards":v["items"]}), RewardUse::Inventory)?;
        if items.is_empty() {
            return Err(Fault::bad());
        }
        let (_awards, changes) =
            economy::admin_rewards(&mut tx, uid, &items.into_iter().collect::<Vec<_>>())
                .await?
                .map_err(|code| {
                    if code == 1812 {
                        Fault(409, "pet_warehouse_full")
                    } else {
                        Fault(400, "unsupported_grant")
                    }
                })?;
        frames = changes;
    } else if action == "remove_instance" {
        if !economy::admin::remove(&mut tx, uid, id("instance_id")?, true).await? {
            return Err(Fault(404, "instance_not_found"));
        }
    } else {
        let count = if action == "remove_item" {
            0
        } else {
            v["count"]
                .as_i64()
                .filter(|n| (0..=2_000_000_000).contains(n))
                .ok_or(Fault::bad())?
        };
        if !economy::admin::set(&mut tx, uid, id("item_id")?, count).await? {
            return Err(Fault::bad());
        }
    }
    actions::audit(
        &mut tx,
        actor,
        "accounts.items.mutate",
        Some(uid),
        "ok",
        &v.to_string(),
    )
    .await?;
    tx.commit().await?;
    let (kicked, delivered) = if action == "grant" {
        let live = network::current_peer(uid as u32).filter(|p| p.player.epoch == epoch);
        (
            false,
            live.is_some_and(|p| {
                frames
                    .into_iter()
                    .all(|(id, seq, data)| p.send(id, seq, data.into()).is_ok())
            }),
        )
    } else {
        (network::kick_through(uid as u32, epoch), false)
    };
    Ok(json!({"ok":true,"action":action,"kicked_online":kicked,"delivered_live":delivered}))
}
pub(super) fn rewards(v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["channel", "group", "query", "offset"])?;
    let channel = actions::text(v, "channel", 10)?;
    if !matches!(channel, "codes" | "mail") {
        return Err(Fault::bad());
    }
    let raw = v["query"].as_str().unwrap_or("");
    // The original operator UI uses Python str.strip().casefold() without NFKC.
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    let query = crate::accounts::case_fold(trimmed.chars());
    let group = v["group"].as_str().unwrap_or("");
    let offset = v
        .get("offset")
        .map_or(Some(0), Value::as_i64)
        .filter(|n| (0..=1000000).contains(n))
        .ok_or(Fault::bad())? as usize;
    if query.len() > 512 || group.len() > 128 {
        return Err(Fault::bad());
    }
    let index = &*REWARD_INDEX;
    let selected = if channel == "mail" { &index.mail } else { &index.codes };
    let groups: Vec<_> = selected.groups.keys().collect();
    let rows = if group.is_empty() {
        selected.all.as_slice()
    } else {
        selected.groups.get(group).map(Vec::as_slice).unwrap_or_default()
    };
    let mut items = Vec::new();
    let usage = if channel == "mail" { RewardUse::Mail } else { RewardUse::Code };
    let item = |r: &Reward| json!({"id":r.0,"name":r.1,"group":r.2,"maximum":usage.maximum(r)});
    let total = if query.is_empty() {
        items.extend(rows.iter().skip(offset).take(24).map(|&i| item(&REWARDS[i])));
        rows.len()
    } else if query.bytes().all(|b| b.is_ascii_digit()) {
        // Preserve the original exact decimal ID match, including leading zeros.
        let row = query.parse::<u32>().ok().filter(|id| id.to_string() == query)
            .and_then(lookup).filter(|r| usage.maximum(r) != 0 && (group.is_empty() || group == r.2));
        if let Some(r) = row.filter(|_| offset == 0) {
            items.push(item(r));
        }
        usize::from(row.is_some())
    } else {
        let mut total = 0;
        for &i in rows {
            if index.names[i].contains(&query) {
                if total >= offset && items.len() < 24 {
                    items.push(item(&REWARDS[i]));
                }
                total += 1;
            }
        }
        total
    };
    Ok(json!({"items":items,"groups":groups,"total":total,"page_size":24}))
}
fn world_level(row: &sqlx::postgres::PgRow) -> u32 {
    #[derive(Clone, PartialEq, prost::Message)]
    struct SavedWorld {
        #[prost(uint32, tag = "12")]
        level: u32,
    }
    row.get::<Option<i32>, _>("world_selected").map(|v| v as u32).unwrap_or_else(|| {
        let saved = row.get::<Option<&[u8]>, _>("world_source");
        SavedWorld::decode(saved.unwrap_or(include_bytes!("../../content/starter-main.pb")))
            .map_or(0, |s| s.level)
    })
}
pub(super) fn summary_query<'a>(extra_columns: &'static str) -> sqlx::QueryBuilder<'a, sqlx::Postgres> {
    let mut query = sqlx::QueryBuilder::new(
        "SELECT p.uid AS native_uid, coalesce(p.public_label,p.uid) AS uid,
        p.username,p.slot,p.name,p.level,p.registered_at,p.last_join,p.password_version,p.world_selected,
        CASE WHEN p.world_selected IS NULL THEN p.main_snapshot END AS world_source,
        m.revision AS mute_revision,b.revision AS ban_revision,
        ceil(extract(epoch FROM m.expires))::bigint AS mute_expires_at,
        ceil(extract(epoch FROM b.expires))::bigint AS ban_expires_at,
        coalesce(h.likes,0) AS likes, gm.uid IS NOT NULL AS gm,greatest(p.last_join,r.last_seen) AS last_active"
    );
    query.push(extra_columns).push(" FROM of_native_players p
        LEFT JOIN of_native_gm gm ON p.uid=gm.uid LEFT JOIN of_native_homes h ON p.uid=h.uid
        LEFT JOIN of_native_referral_presence r ON p.uid=r.uid
        LEFT JOIN of_native_mutes m ON p.uid=m.uid AND (m.expires IS NULL OR m.expires>now())
        LEFT JOIN of_native_bans b ON p.uid=b.uid AND (b.expires IS NULL OR b.expires>now())");
    query
}
pub(super) fn summary(row: &sqlx::postgres::PgRow, online: bool) -> Value {
    let last = row.get::<i64, _>("last_join");
    let uid:i64=row.get("uid");
    let ban=row.get::<Option<i64>,_>("ban_revision");
    let mute=row.get::<Option<i64>,_>("mute_revision");
    json!({"uid":uid,"uid_text":uid.to_string(),"username":row.get::<&str,_>("username"),"account_ref":row.get::<&str,_>("slot"),
        "muted":mute.is_some(),"banned":ban.is_some(),"mute_revision":mute,"ban_revision":ban,
        "ban_expires_at":row.get::<Option<i64>,_>("ban_expires_at"),"mute_expires_at":row.get::<Option<i64>,_>("mute_expires_at"),
        "nickname":row.get::<&str,_>("name"),"level":row.get::<i32,_>("level"),"is_online":online,
        "has_character":last>0,"password_version":row.get::<i64,_>("password_version"),"is_gm":row.get::<bool,_>("gm"),
        "garden_likes":row.get::<i64,_>("likes"),"world_level":world_level(row),
        "create_time":row.get::<i64,_>("registered_at"),"last_login_time":last,"last_active_time":row.get::<i64,_>("last_active")})
}
pub(super) async fn detail(db: &PgPool, slot: &str) -> Result<Value, Fault> {
    let mut query = summary_query(", coalesce(p.source_local_uid,p.uid) AS source_uid,p.exp,p.sex,p.birthday,p.sign");
    query.push(" WHERE p.slot=").push_bind(slot);
    let row = query.build().fetch_optional(db).await?.ok_or(Fault(404,"not_found"))?;
    let uid: i64 = row.get("native_uid");
    let joined: i64 = row.get("last_join");
    let mut account = summary(&row,network::online(uid as u32));
    account["player_id"] = json!(row.get::<i64,_>("source_uid"));
    account["exp"] = json!(row.get::<i64,_>("exp"));
    account["sex"] = json!(row.get::<i32,_>("sex"));
    account["birthday"] = json!(row.get::<&str,_>("birthday"));
    account["sign"] = json!(row.get::<&str,_>("sign"));
    let mut bag = Vec::new();
    let mut counts = BTreeMap::new();
    let mut instances = Vec::new();
    let mut instance_counts: BTreeMap<&str, usize> =
        ["weapon", "armor", "poster", "pet", "treasure", "other"]
            .into_iter()
            .map(|k| (k, 0))
            .collect();
    let mut characters = Vec::new();
    if joined != 0 {
        for item in economy::inventory(db, uid).await? {
            let Some(info) = item.main_item else { continue };
            let id = info.item_id;
            let model = lookup(id);
            let (kind, count, inst, level, strength, star, wearer, locked) = match info.item {
                Some(Item::BaseItem(base)) => ("base_item", base.num, 0, 0, 0, 0, 0, false),
                Some(Item::Weapon(x)) => (
                    "weapon",
                    1,
                    x.instance_id,
                    x.level,
                    x.strength_level,
                    x.star,
                    x.wearer_id,
                    x.is_lock,
                ),
                Some(Item::Armor(x)) => (
                    "armor",
                    1,
                    x.instance_id,
                    x.level,
                    x.strength_level,
                    0,
                    x.wearer_id,
                    x.is_lock,
                ),
                Some(Item::Poster(x)) => {
                    ("poster", 1, x.instance_id, 0, 0, x.star, x.wearer_id, false)
                }
                Some(Item::Pet(x)) => ("pet", 1, x.instance_id, x.level, 0, x.star, 0, false),
                Some(Item::Treasure(x)) => ("treasure", 1, x.instance_id, 0, 0, 0, 0, false),
                Some(Item::Character(_)) => ("character", 1, 0, 0, 0, 0, 0, false),
                Some(Item::Outfit(_)) => ("outfit", 1, 0, 0, 0, 0, 0, false),
                Some(Item::Inscription(x)) => ("inscription", 1, 0, x.level, 0, 0, 0, false),
                None => continue,
            };
            let name = label(id);
            let group = model.map_or("其他", |r| r.2.as_str());
            if inst != 0 {
                *instance_counts.get_mut(kind).unwrap() += 1;
                instances.push(json!({"instance_id":inst,"item_id":id,"name":name,"group":group,"kind":kind,
                    "level":level,"strength_level":strength,"star":star,"wearer_id":wearer,"is_lock":locked}));
            } else if count > 0 {
                counts.insert(id, count);
                let mut row = json!({"item_id":id,"name":name,"group":group,"kind":kind,"count":count,"editable":kind=="base_item"&&id!=1,
                    "maximum":model.map(|r|r.3).filter(|n|*n>0).unwrap_or(1000000000)});
                if kind == "inscription" {
                    row["level"] = json!(level);
                }
                bag.push(row);
            }
        }
        instances.sort_by_key(|r| std::cmp::Reverse(r["instance_id"].as_u64()));
        instances.truncate(300);
        bag.sort_by_key(|r| r["item_id"].as_u64());
        for ch in economy::characters(db, uid).await? {
            characters.push(json!({"character_id":ch.character_id,"name":label(ch.character_id),"level":ch.level,"max_level":ch.max_level,"star":ch.star}));
        }
    }
    let currencies: Vec<_> = [101, 102, 103, 104, 105, 106, 107, 127, 128]
        .into_iter()
        .map(|id| json!({"item_id":id,"name":label(id),"count":counts.get(&id).unwrap_or(&0)}))
        .collect();
    Ok(
        json!({"account":account,"currencies":currencies,"bag_items":bag,"instance_items":instances,"instance_counts":instance_counts,"characters":characters}),
    )
}
