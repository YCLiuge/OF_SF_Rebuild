use super::*;

fn resident_request_allowed(req: &pb::GardenPlaceCharacterReq, label: &str) -> bool {
    use crate::profile::roster::{available, EXPLORER};
    match req.character_id {
        0 => false,
        // No authored qualification. Only an opted-in owner may recall a stale row.
        EXPLORER => req.is_remove && available(EXPLORER, label),
        // A change of resource pack must not strand an existing resident.
        // Recall checks the owner's original character and seat in the transaction.
        id => req.is_remove || available(id, label),
    }
}

#[test]
fn explorer_home_placement_is_blocked_even_when_enabled() {
    let mut req = pb::GardenPlaceCharacterReq {
        character_id: crate::profile::roster::EXPLORER, ..Default::default()
    };
    let enabled = "5099-03-01-06-20-13";
    assert!(!resident_request_allowed(&req, enabled));
    assert!(!resident_request_allowed(&req, ""));
    req.is_remove = true;
    assert!(resident_request_allowed(&req, enabled));
    assert!(!resident_request_allowed(&req, "5099-03-01-06-20-12"));
    req.character_id = 101001;
    req.is_remove = false;
    assert!(resident_request_allowed(&req, ""));
}

#[test]
fn restored_residents_require_resources_for_new_placements_but_remain_recoverable() {
    let mut req = pb::GardenPlaceCharacterReq {
        character_id: 102003,
        furniture_id: -12,
        ..Default::default()
    };
    for label in ["", "2026-11-25-19-54-41"] {
        assert!(!resident_request_allowed(&req, label));
    }
    assert!(resident_request_allowed(&req, "5072-07-23-21-41-38"));
    assert!(resident_request_allowed(&req, "5099-03-01-06-20-13"));
    req.is_remove = true;
    assert!(resident_request_allowed(&req, ""));
    req.character_id = 0;
    assert!(!resident_request_allowed(&req, ""));
}

pub(super) struct Catalog {
    pub(super) fixed: anchors::Anchors,
    furniture: HashMap<u32, i32>,
    qualification: HashMap<u32, (u32, i64)>,
}
#[derive(Clone, Copy)]
struct Controller {
    owner: i64,
    instance: i64,
    handle: i64,
    offset: i32,
    count: i32,
}

impl Catalog {
    pub(super) fn load(
        root: &Path,
        fixed: &serde_json::Value,
        settings: &HashMap<&str, i32>,
    ) -> Result<Self> {
        let chairs = config(root, "GardenCharacterSeats")?;
        let roles = config(root, "Character")?;
        let tier = settings
            .get("Character_HomeDisplay_Condition")
            .copied()
            .context("display qualification")?
            .checked_sub(1)
            .context("invalid display qualification")? as usize;
        let rewards: HashMap<_, _> = roles["character_achieve_reward"]["datas"]
            .as_array()
            .context("character reward tiers")?
            .iter()
            .filter_map(|r| {
                let threshold = r["achieve_reward_info"].get(tier)?;
                Some((
                    id(r, "i_d"),
                    (
                        id(threshold, "unlock_item_i_d"),
                        i64::from(id(threshold, "unlock_item_count")),
                    ),
                ))
            })
            .collect();
        let qualification = roles["character"]["datas"]
            .as_array()
            .context("character catalog")?
            .iter()
            .filter_map(|r| Some((id(r, "i_d"), *rewards.get(&id(r, "achieve_reward_i_d"))?)))
            .collect();
        let fixed = fixed["seats"]
            .as_object()
            .context("home fixed seats")?
            .iter()
            .map(|(k, v)| Ok((k.parse()?, v.as_i64().context("seat count")? as i32)))
            .collect::<Result<_>>()?;
        let furniture = chairs["seats"]
            .as_object()
            .context("garden seat templates")?
            .iter()
            .map(|(k, v)| Ok((k.parse()?, v.as_i64().context("seat count")? as i32)))
            .collect::<Result<_>>()?;
        Ok(Self {
            fixed: anchors::Anchors::new(fixed),
            furniture,
            qualification,
        })
    }
    fn controllers(&self, owner: i64, fid: i64, item: u32) -> Vec<Controller> {
        let Some(&count) = self.furniture.get(&item) else {
            return vec![];
        };
        let mut out = vec![Controller {
            owner,
            instance: fid,
            handle: -fid,
            offset: 0,
            count,
        }];
        if item == 5043910 && fid <= (i64::MAX - 2) / 100 {
            for i in [1, 2] {
                out.push(Controller {
                    owner,
                    instance: fid,
                    handle: fid * 100 + i,
                    offset: i as i32 * count,
                    count,
                })
            }
        }
        out
    }
    pub(super) fn handles(&self, fid: i64, item: u32) -> Vec<i64> {
        self.controllers(0, fid, item)
            .into_iter()
            .map(|c| c.handle)
            .collect()
    }
    async fn resolve(
        &self,
        tx: &mut Tx<'_>,
        key: Key,
        handle: i64,
        held: bool,
    ) -> Result<Option<Controller>> {
        let Some(primary) = handle.checked_abs().filter(|n| *n > 0) else {
            return Ok(None);
        };
        let mut candidates = vec![primary];
        if handle >= 101 && matches!(handle % 100, 1 | 2) {
            candidates.insert(0, handle / 100)
        }
        let rows:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT fid,player,item FROM of_native_home_furniture WHERE room=$1 AND fid=ANY($2) UNION ALL SELECT fid,player,item FROM of_native_home_hand WHERE $3 AND room=$1 AND fid=ANY($2)").bind(furniture_room(key)).bind(&candidates).bind(held).fetch_all(&mut **tx).await?;
        for fid in candidates {
            if let Some(&(_, owner, item)) = rows.iter().find(|r| r.0 == fid) {
                for c in self.controllers(owner, fid, item as u32) {
                    if c.handle == handle || (c.offset == 0 && fid == handle) {
                        return Ok(Some(c));
                    }
                }
            }
        }
        Ok(None)
    }
}
pub(super) fn recall_notice(s: &Scene, p: &Peer, key: Key, cid: u32) {
    let body: Bytes = pb::GardenPlaceCharacterNotice {
        status: 1,
        remove_character_id: cid,
        ..Default::default()
    }
    .encode_to_vec()
    .into();
    s.publish_room(key, 2628, body.clone(), Some(p.player.uid));
    if p.send(2628, 0, body).is_err() {
        p.disconnect()
    }
}
impl Housing {
    pub(super) async fn sit(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let req = pb::SceneSitChairReq::decode(packet.body.clone())?;
        let mut rsp = pb::SceneSitChairRsp {
            status: 1,
            chair_id: req.chair_id,
            seat_id: req.seat_id,
            is_sit: req.is_sit,
            player_id: p.player.uid,
        };
        if let Some(owner) = Scene::fashion_owner(req.chair_id) {
            let equipment = s
                .support_slot(key, owner, false)
                .filter(|id| self.fashion.contains(id))
                .map(|v| (v, v));
            (rsp.status, rsp.seat_id) =
                s.passenger(key, p, owner, req.seat_id, req.is_sit, false, equipment);
        } else if !req.is_sit {
            // The object may already be gone. Only the actor's recorded seat can be released.
            s.sit(key, p, &mut rsp);
        } else if let Some(count) = self.seats.fixed.seats(key, req.chair_id) {
            if (0..count).contains(&req.seat_id) {
                s.sit(key, p, &mut rsp);
            } else {
                rsp.status = 3;
            }
        } else if furniture_scene(key.0) {
            // Keep furniture lookup, the resident check and admission ordered with
            // placement/removal. Fixed seats never wait on a database transaction.
            let _gate = self.gate(furniture_room(key)).await;
            let mut tx = db.begin().await?;
            let control = self.seats.resolve(&mut tx, key, req.chair_id, true).await?;
            if let Some(c) = control.filter(|c| (0..c.count).contains(&req.seat_id)) {
                rsp.chair_id = c.handle;
                if i64::from(key.1) == c.owner
                    && occupied(&mut tx, c.owner, c.instance, c.offset + req.seat_id).await?
                {
                    rsp.status = 581;
                }
            } else {
                rsp.status = 3;
            }
            tx.commit().await?;
            if rsp.status == 1 {
                s.sit(key, p, &mut rsp);
            }
        } else {
            rsp.status = 3;
        }
        send(p, 1802, packet.packet_id, rsp)
    }
    pub(super) async fn vehicle(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let q = pb::SceneSitVehicleReq::decode(packet.body.clone())?;
        let mut equipped = None;
        if q.is_sit {
            if let Some(slot) = s.support_slot(key, q.chair_id, true) {
                let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND instance AND item_key=$2").bind(i64::from(q.chair_id)).bind(i64::from(slot)).fetch_optional(db).await?;
                if let Some(info) = raw
                    .as_deref()
                    .map(pb::ItemDetail::decode)
                    .transpose()?
                    .and_then(|d| d.main_item)
                {
                    if let Some(pb::item_info::Item::Weapon(w)) = info.item {
                        if w.instance_id == slot
                            && w.weapon_id == info.item_id
                            && matches!(
                                w.weapon_id,
                                1009001 | 1009002 | 1009003 | 1009006 | 1009007 | 1009015
                            )
                        {
                            equipped = Some((slot, w.weapon_id))
                        }
                    }
                }
            }
        }
        let (status, seat_id) =
            s.passenger(key, p, q.chair_id, q.seat_id, q.is_sit, true, equipped);
        send(
            p,
            2766,
            packet.packet_id,
            pb::SceneSitVehicleRsp {
                status,
                seat_id,
                player_id: p.player.uid,
                chair_id: q.chair_id,
                is_sit: q.is_sit,
            },
        )
    }
    pub(super) async fn resident(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let q = pb::GardenPlaceCharacterReq::decode(packet.body.clone())?;
        if !resident_request_allowed(&q, &p.resource_version) {
            return send(
                p,
                2626,
                packet.packet_id,
                pb::GardenPlaceCharacterRsp {
                    status: 3,
                    ..Default::default()
                },
            );
        }
        let mut rsp = pb::GardenPlaceCharacterRsp {
            status: 1,
            character_id: q.character_id,
            seat_id: q.seat_id,
            furniture_id: q.furniture_id,
            is_remove: q.is_remove,
        };
        let uid = i64::from(p.player.uid);
        let home = (PLAZA, p.player.uid);
        let mut tx = db.begin().await?;
        Self::db_gate(&mut tx, p.player.uid).await?;
        Self::actor(&mut tx, p).await?;
        let current: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT fid,data FROM of_native_home_residents WHERE owner=$1 AND character=$2",
        )
        .bind(uid)
        .bind(i64::from(q.character_id))
        .fetch_optional(&mut *tx)
        .await?;
        if q.is_remove {
            if let Some((fid, raw)) = current {
                let was = pb::ScenePlacedCharacter::decode(raw.as_slice())?;
                if q.furniture_id != 0
                    && (q.seat_id != was.seat_id
                        || (q.furniture_id != was.furniture_id
                            && !(q.furniture_id == fid && was.furniture_id == -fid)))
                {
                    rsp.status = 1706
                } else {
                    sqlx::query(
                        "DELETE FROM of_native_home_residents WHERE owner=$1 AND character=$2",
                    )
                    .bind(uid)
                    .bind(i64::from(q.character_id))
                    .execute(&mut *tx)
                    .await?;
                    tx.commit().await?;
                    rsp.furniture_id = was.furniture_id;
                    rsp.seat_id = was.seat_id;
                    s.patch_residents(p.player.uid, |residents| {
                        residents.retain(|v| v.character_id != q.character_id);
                    });
                    recall_notice(s, p, home, q.character_id);
                }
            } else {
                rsp.status = 1706
            }
        } else if key != home {
            rsp.status = 1703
        } else if let Some(c) = self
            .seats
            .resolve(&mut tx, key, q.furniture_id, false)
            .await?
        {
            if c.owner != uid {
                rsp.status = 1706
            } else if !(0..c.count).contains(&q.seat_id) {
                rsp.status = 3
            } else {
                rsp.furniture_id = c.handle;
                let (lead, actor) = resident_profile(&mut tx, uid, q.character_id).await?;
                let Some(actor) = actor else {
                    rsp.status = 430;
                    return send(p, 2626, packet.packet_id, rsp);
                };
                if lead == q.character_id {
                    rsp.status = 1704
                } else if !self.qualified(&mut tx, uid, &actor).await? {
                    rsp.status = 1703
                } else if current.is_some() {
                    rsp.status = 1705
                } else if s.seat_used(key, c.handle, q.seat_id)
                    || occupied(&mut tx, uid, c.instance, c.offset + q.seat_id).await?
                {
                    rsp.status = 1709
                } else {
                    let outfit_preset = Some(resident_outfit(&mut tx, uid, &actor).await?);
                    let v = pb::ScenePlacedCharacter {
                        character_id: q.character_id,
                        furniture_id: c.handle,
                        seat_id: q.seat_id,
                        outfit_preset,
                    };
                    sqlx::query("INSERT INTO of_native_home_residents VALUES($1,$2,$3,$4,$5)")
                        .bind(uid)
                        .bind(i64::from(q.character_id))
                        .bind(c.instance)
                        .bind(c.offset + q.seat_id)
                        .bind(v.encode_to_vec())
                        .execute(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    s.patch_residents(p.player.uid, |residents| {
                        match residents.binary_search_by_key(&v.character_id, |c| c.character_id) {
                            Ok(i) => residents[i] = v.clone(),
                            Err(i) => residents.insert(i, v.clone()),
                        }
                    });
                    s.publish_room(
                        home,
                        2628,
                        pb::GardenPlaceCharacterNotice {
                            status: 1,
                            character: Some(v),
                            ..Default::default()
                        }
                        .encode_to_vec()
                        .into(),
                        None,
                    )
                }
            }
        } else {
            let known: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM of_native_home_furniture WHERE room=$1 AND fid=$2)",
            )
            .bind(uid)
            .bind(q.furniture_id)
            .fetch_one(&mut *tx)
            .await?;
            rsp.status = if known { 3 } else { 1706 }
        }
        send(p, 2626, packet.packet_id, rsp)
    }
    async fn qualified(&self, tx: &mut Tx<'_>, uid: i64, actor: &pb::Character) -> Result<bool> {
        let Some(&(item, target)) = self.seats.qualification.get(&actor.character_id) else {
            return Ok(false);
        };
        crate::economy::permanent::home_display_unlocked(tx, uid, actor, item, target).await
    }
}

async fn resident_profile(
    tx: &mut Tx<'_>,
    uid: i64,
    cid: u32,
) -> Result<(u32, Option<pb::Character>)> {
    let (raw, party, role): (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT CASE WHEN p.party IS NULL OR c.payload IS NULL THEN p.main_snapshot END,
                       p.party, c.payload FROM of_native_players p LEFT JOIN of_native_econ_characters c
                       ON c.uid=p.uid AND c.character_id=$2 WHERE p.uid=$1")
            .bind(uid).bind(i64::from(cid)).fetch_one(&mut **tx).await?;
    let main = if party.is_none() || role.is_none() {
        pb::PlayerMainDataRsp::decode(
            raw.as_deref()
                .unwrap_or(include_bytes!("../../content/starter-main.pb")),
        )?
    } else {
        pb::PlayerMainDataRsp::default()
    };
    let lead = party
        .as_deref()
        .map(pb::Team::decode)
        .transpose()?
        .or(main.team)
        .unwrap_or_default()
        .char1;
    let actor = match role {
        Some(bytes) => Some(pb::Character::decode(bytes.as_slice())?),
        None => main.characters.into_iter().find(|c| c.character_id == cid),
    };
    Ok((lead, actor.filter(|c| c.character_id == cid)))
}

/// A resident only needs the current outfit, even on a full warehouse profile.
async fn resident_outfit(
    tx: &mut Tx<'_>,
    uid: i64,
    actor: &pb::Character,
) -> Result<pb::SceneCharacterOutfitPreset> {
    let ids = Scene::outfit_keys(actor);
    let mut items = Vec::with_capacity(ids.len());
    if !ids.is_empty() {
        let rows: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)",
        ).bind(uid).bind(ids).fetch_all(&mut **tx).await?;
        for row in rows {
            items.push(pb::ItemDetail::decode(row.as_slice())?);
        }
    }
    Ok(Scene::resident_outfit(actor, &items))
}
async fn occupied(tx: &mut Tx<'_>, uid: i64, fid: i64, seat: i32) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM of_native_home_residents WHERE owner=$1 AND fid=$2 AND seat=$3)",
    )
    .bind(uid)
    .bind(fid)
    .bind(seat)
    .fetch_one(&mut **tx)
    .await?)
}
