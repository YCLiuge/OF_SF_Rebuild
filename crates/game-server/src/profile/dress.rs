use super::*;
use anyhow::{Context, Result};
use pb::item_info::Item;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(Default)]
pub(super) struct Catalog {
    fashion: HashMap<u32, (u32, u32, u32)>,
    sex: HashMap<u32, u32>,
    fallback: HashMap<u32, [u32; 3]>,
    fashion_sex: HashMap<u32,u32>,
    tools: HashMap<u32, u32>,
    umbrellas: HashSet<u32>,
    badges: HashSet<u32>,
}
fn num(v: &Value, k: &str) -> u32 {
    v[k].as_u64().unwrap_or(0) as u32
}
fn rows(root: &Path, file: &str, key: &str) -> Result<Vec<Value>> {
    let raw: Value = serde_json::from_slice(&std::fs::read(
        root.join("data").join(format!("{file}.json")),
    )?)?;
    raw[key]["datas"]
        .as_array()
        .cloned()
        .context("wardrobe catalog")
}
impl Catalog {
    fn add_character(&mut self, row: &Value) {
        let id = num(row, "i_d");
        self.sex.insert(id, num(row, "new_sex_type"));
        let mut defaults = [num(row, "hat_i_d"), num(row, "hair_i_d"), num(row, "cloth_i_d")];
        if roster::hidden(id) && defaults[1..] == [0, 0] {
            let issued = roster::issued_outfit(id);
            defaults = [issued.hat, issued.hair, issued.clothes];
        }
        self.fallback.insert(id, defaults);
    }

    pub(super) fn load(root: &Path) -> Result<Self> {
        let mut s = Self::default();
        for r in rows(root, "Fashion", "fashion_info")? {
            s.fashion_sex.insert(num(&r,"i_d"),num(&r,"new_sex_type"));
            if r["asset_full_name"].as_str().is_some_and(|s| !s.is_empty()) {
                s.fashion.insert(
                    num(&r, "i_d"),
                    (
                        num(&r, "new_fashion_type"),
                        num(&r, "new_sex_type"),
                        num(&r, "only_character_i_d"),
                    ),
                );
            }
        }
        for r in rows(root, "Character", "character")? {
            s.add_character(&r);
        }
        for r in rows(root, "Weapon", "weapon")? {
            if num(&r, "new_weapon_system_type") == 6 {
                s.tools.insert(num(&r, "i_d"), num(&r, "new_weapon_type"));
            }
        }
        for r in rows(root, "Umbrella", "umbrella")? {
            let id = num(&r, "i_d");
            if id == num(&r, "item_i_d") {
                s.umbrellas.insert(id);
            }
        }
        for r in rows(root, "Item", "item")? {
            let id = num(&r, "i_d");
            if num(&r, "new_bag_item_tag") == pb::EBagItemTag::Badge as u32
                && num(&r, "icon_i_d") > 0
                && !(id == 5180 || (5439..5471).contains(&id))
            {
                s.badges.insert(id);
            }
        }
        Ok(s)
    }
}
pub(crate) fn outfits(o: &pb::OutfitPreset) -> [(u32, u32); 13] {
    macro_rules! parts{($(($a:ident,$d:ident)),*)=>{[$((o.$a,o.$d)),*]}}
    parts!(
        (hat, hat_dye_scheme_index),
        (hair, hair_dye_scheme_index),
        (clothes, clothes_dye_scheme_index),
        (ornament, ornament_dye_scheme_index),
        (pend_top, pend_top_dye_scheme_index),
        (pend_chest, pend_chest_dye_scheme_index),
        (pend_pelvis, pend_pelvis_dye_scheme_index),
        (pend_up_face, pend_up_face_dye_scheme_index),
        (pend_down_face, pend_down_face_dye_scheme_index),
        (pend_left_hand, pend_left_hand_dye_scheme_index),
        (pend_right_hand, pend_right_hand_dye_scheme_index),
        (pend_left_foot, pend_left_foot_dye_scheme_index),
        (pend_right_foot, pend_right_foot_dye_scheme_index)
    )
}
fn tools(a: &pb::CharacterAppearance) -> [(u32, u32, u32); 8] {
    [
        (a.insect_net_instance_id, 7, 1004001),
        (a.logging_axe_instance_id, 5, 1002001),
        (a.water_bottle_instance_id, 8, 1005001),
        (a.mining_hammer_instance_id, 6, 1003001),
        (a.collection_gloves_instance_id, 4, 1001001),
        (a.fishing_rod_instance_id, 18, 1006001),
        (a.vehicle_instance_id, 21, 0),
        (a.shovel_instance_id, 22, 0),
    ]
}
type Bag = HashMap<(bool, u32), pb::ItemDetail>;
pub(crate) async fn worn_dyes(tx:&mut sqlx::Transaction<'_,sqlx::Postgres>,uid:i64,actor:&pb::ScenePlayer,outfit:u32,index:u32)->anyhow::Result<Vec<(u32,pb::SceneCharacterOutfitPreset)>>{
    let Some(t)=&actor.team else{return Ok(vec![])};
    let fresh:bool=sqlx::query_scalar("SELECT main_snapshot IS NULL FROM of_native_players WHERE uid=$1").bind(uid).fetch_one(&mut **tx).await?;
    let mut roster=crate::economy::gear::roster(tx,uid,fresh).await?;
    let mut chars=vec![];
    for member in [&t.char1,&t.char2,&t.char3].into_iter().flatten(){
        if let Some(c)=roster.remove(&member.char_id){if c.outfit_presets.get(c.in_use_outfit_preset_index as usize).is_some_and(|o|outfits(o).contains(&(outfit,index))){chars.push(c);}}
    }
    if chars.is_empty(){return Ok(vec![])}
    let team=pb::Team{char1:chars[0].character_id,char2:chars.get(1).map_or(0,|c|c.character_id),char3:chars.get(2).map_or(0,|c|c.character_id)};
    let main=pb::PlayerMainDataRsp{team:Some(team),characters:chars,..Default::default()};
    let gear=crate::economy::gear::team_inventory(tx,uid,&main).await?;
    let t=Scene::appearance(&main,&gear).team.unwrap_or_default();
    Ok([t.char1,t.char2,t.char3].into_iter().flatten().filter_map(|c|Some((c.char_id,c.outfit_preset?))).collect())
}
impl Catalog {
    fn reset_cross_dress(&self, c: &mut pb::Character, sex: u32) -> bool {
        let [hat, hair, clothes] = self.fallback.get(&c.character_id).copied().unwrap_or_default();
        let mut changed = false;
        for o in &mut c.outfit_presets {
            // The issued donor pieces of 102004 are tagged with the donor's sex.
            // They remain wearable, including their saved dyes, when a buff ends.
            macro_rules! reset {
                ($slot:ident, $dye:ident, $value:expr) => {
                    if o.$slot != $value
                        && self.fashion_sex.get(&o.$slot).is_some_and(|v| *v != 0 && *v != sex)
                    {
                        o.$slot = $value;
                        o.$dye = 0;
                        changed = true;
                    }
                };
            }
            if o.hat != hat {
                reset!(hat, hat_dye_scheme_index, 0);
            }
            reset!(hair, hair_dye_scheme_index, hair);
            reset!(clothes, clothes_dye_scheme_index, clothes);
            reset!(ornament, ornament_dye_scheme_index, 0);
            reset!(pend_top, pend_top_dye_scheme_index, 0);
            reset!(pend_chest, pend_chest_dye_scheme_index, 0);
            reset!(pend_pelvis, pend_pelvis_dye_scheme_index, 0);
            reset!(pend_up_face, pend_up_face_dye_scheme_index, 0);
            reset!(pend_down_face, pend_down_face_dye_scheme_index, 0);
            reset!(pend_left_hand, pend_left_hand_dye_scheme_index, 0);
            reset!(pend_right_hand, pend_right_hand_dye_scheme_index, 0);
            reset!(pend_left_foot, pend_left_foot_dye_scheme_index, 0);
            reset!(pend_right_foot, pend_right_foot_dye_scheme_index, 0);
        }
        changed
    }

    pub(super) async fn remove_expired(&self,tx:&mut sqlx::Transaction<'_,sqlx::Postgres>,uid:i64,expired:&[u32])->Result<Vec<pb::Character>>{
        let mut updates=vec![];
        for mut c in crate::economy::characters(&mut **tx,uid).await?{
            let sex=self.sex.get(&c.character_id).copied().unwrap_or(0);
            if !((sex==1 && expired.contains(&481)) || (sex==2 && expired.contains(&491))){continue}
            if self.reset_cross_dress(&mut c, sex) {
                sqlx::query("INSERT INTO of_native_econ_characters(uid,character_id,payload) VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(c.character_id)).bind(c.encode_to_vec()).execute(&mut **tx).await?;
                updates.push(c);
            }
        }
        Ok(updates)
    }
    fn valid(&self, bag: &Bag, cid: u32, look: &pb::OutfitPreset, cross: bool) -> bool {
        let sex = self.sex.get(&cid).copied().unwrap_or(0);
        let defaults = self.fallback.get(&cid).copied().unwrap_or_default();
        outfits(look).into_iter().enumerate().all(|(slot, (id, dye))| {
            if id == 0 {
                return dye == 0;
            }
            let Some(&(part, gender, wearer)) = self.fashion.get(&id) else {
                return false;
            };
            let fits = part == slot as u32 || (slot == 3 && part >= 3);
            let opposite = gender != 0 && gender != sex;
            let restricted = wearer != 0 && wearer != cid && !(cross && opposite && slot == 1);
            if !fits || (defaults.get(slot) != Some(&id) && ((opposite && !cross) || restricted)) {
                return false;
            }
            let item = bag.get(&(false, id)).and_then(|d| d.main_item.as_ref()).and_then(|m| m.item.as_ref());
            matches!(item, Some(Item::Outfit(o)) if o.outfit_id == id
                && o.dye_schemes.get(dye as usize).is_some_and(|d| d.is_un_lock))
        })
    }
    fn owns_tool(&self, bag: &Bag, id: u32, kind: u32) -> bool {
        bag.get(&(true, id))
            .and_then(|d| d.main_item.as_ref())
            .is_some_and(|m| {
                matches!(&m.item, Some(Item::Weapon(w))
                    if w.weapon_id == m.item_id && w.instance_id == id
                        && self.tools.get(&w.weapon_id) == Some(&kind))
            })
    }
    fn appearance(&self, bag: &Bag, legacy: &HashSet<u32>, a: &pb::CharacterAppearance) -> bool {
        let owns = |id, tag| {
            bag.get(&(false, id))
                .and_then(|d| d.main_item.as_ref())
                .is_some_and(|m| {
                    m.item_id == id
                        && m.item_tag == tag
                        && matches!(&m.item,Some(Item::BaseItem(b)) if b.num>0)
                })
        };
        if a.badge != 0
            && a.badge != 5000
            && (!self.badges.contains(&a.badge) || !owns(a.badge, pb::EBagItemTag::Badge as i32))
        {
            return false;
        }
        let umbrella = a.umbrella_id;
        if umbrella != 0
            && (!self.umbrellas.contains(&umbrella)
                || (!legacy.contains(&umbrella)
                    && !owns(umbrella, pb::EBagItemTag::Umbrella as i32)))
        {
            return false;
        }
        tools(a).into_iter().all(|(id, kind, starter)| {
            id == 0 || (starter == id && legacy.contains(&id)) || self.owns_tool(bag, id, kind)
        })
    }
}
enum Choice {
    Set(Option<pb::OutfitPreset>),
    Switch(u32),
    Hide(Option<pb::OutfitHideInfo>),
    Appearance(Option<pb::CharacterAppearance>),
}
impl Choice {
    fn read(packet: &Packet) -> Result<(u32, Self)> {
        Ok(match packet.msg_id {
            1657 => {
                let q = pb::OutfitPresetUpdateReq::decode(packet.body.clone())?;
                (q.char_id, Self::Set(q.preset))
            }
            1659 => {
                let q = pb::OutfitPresetSwitchReq::decode(packet.body.clone())?;
                (q.char_id, Self::Switch(q.use_preset_index))
            }
            1661 => {
                let q = pb::OutfitHideSwitchReq::decode(packet.body.clone())?;
                (q.char_id, Self::Hide(q.hide_info))
            }
            _ => {
                let q = pb::UpdateCharacterAppearanceReq::decode(packet.body.clone())?;
                (q.char_id, Self::Appearance(q.appearance))
            }
        })
    }
    fn reply(&self, p: &Peer, q: &Packet, id: u32, status: i32) -> Result<()> {
        let char_id = if status == 1 { id } else { 0 };
        let out = match self {
            Self::Set(preset) => pb::OutfitPresetUpdateRsp {
                status,
                char_id,
                preset: preset.filter(|_| status == 1),
            }
            .encode_to_vec(),
            Self::Switch(index) => pb::OutfitPresetSwitchRsp {
                status,
                char_id,
                use_preset_index: if status == 1 { *index } else { 0 },
            }
            .encode_to_vec(),
            Self::Hide(h) => pb::OutfitHideSwitchRsp {
                status,
                char_id,
                hide_info: h.filter(|_| status == 1),
            }
            .encode_to_vec(),
            Self::Appearance(a) => pb::UpdateCharacterAppearanceRsp {
                status,
                char_id,
                appearance: a.filter(|_| status == 1),
            }
            .encode_to_vec(),
        };
        Ok(p.send(q.msg_id + 1, q.packet_id, out.into())?)
    }
}
impl Catalog {
    pub(super) async fn handle(
        &self,
        pool: &PgPool,
        scene: &Scene,
        p: &Peer,
        packet: &Packet,
    ) -> Result<()> {
        let (cid, choice) = Choice::read(packet)?;
        let uid = i64::from(p.player.uid);
        let mut tx = pool.begin().await?;
        let (raw,party,role):(Option<Vec<u8>>,Option<Vec<u8>>,Option<Vec<u8>>)=sqlx::query_as("SELECT main_snapshot,party,(SELECT payload FROM of_native_econ_characters WHERE uid=p.uid AND character_id=$3) FROM of_native_players p WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE").bind(uid).bind(p.player.epoch).bind(i64::from(cid)).fetch_one(&mut *tx).await?;
        let mut main = pb::PlayerMainDataRsp::decode(raw.as_deref().unwrap_or(INTRO))?;
        let original = match role {
            Some(buf) => Some(pb::Character::decode(buf.as_slice())?),
            None => main
                .characters
                .iter()
                .find(|r| r.character_id == cid)
                .cloned(),
        };
        let Some(mut role) = original else {
            return choice.reply(
                p,
                packet,
                cid,
                if matches!(choice, Choice::Appearance(_)) {
                    430
                } else {
                    3
                },
            );
        };
        let lead = party
            .as_deref()
            .map(pb::Team::decode)
            .transpose()?
            .or(main.team)
            .unwrap_or_default()
            .char1;
        let mut keys = HashSet::new();
        for preset in &role.outfit_presets {
            keys.extend(outfits(preset).into_iter().map(|(id, _)| id))
        }
        match &choice {
            Choice::Set(Some(o)) => keys.extend(outfits(o).into_iter().map(|(id, _)| id)),
            Choice::Appearance(Some(a)) => {
                keys.extend(tools(a).into_iter().map(|(id, _, _)| id));
                keys.extend([a.umbrella_id, a.badge, role.gather_weapon])
            }
            _ => {}
        }
        let keys: Vec<i64> = keys
            .into_iter()
            .filter(|n| *n != 0)
            .map(i64::from)
            .collect();
        let rows:Vec<(bool,i64,Vec<u8>)>=sqlx::query_as("SELECT instance,item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND item_key=ANY($2)").bind(uid).bind(keys).fetch_all(&mut *tx).await?;
        let bag = rows
            .into_iter()
            .map(|(k, id, raw)| Ok(((k, id as u32), pb::ItemDetail::decode(raw.as_slice())?)))
            .collect::<Result<Bag>>()?;
        let previous = role.clone();
        let worn = |c: &pb::Character| {
            c.outfit_presets
                .get(c.in_use_outfit_preset_index as usize)
                .map(|v| (v.hat, v.hair, v.clothes, v.ornament))
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64;
        let effect = match self.sex.get(&cid) {
            Some(1) => 481,
            Some(2) => 491,
            _ => 0,
        };
        let cross = effect != 0 && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_consumable_effects WHERE uid=$1 AND system=1 AND effect=$2 AND ends>$3)").bind(uid).bind(i64::from(effect)).bind(now).fetch_one(&mut *tx).await?;
        match &choice {
            Choice::Set(Some(o))
                if (o.preset_index as usize) < role.outfit_presets.len()
                    && self.valid(&bag, cid, o, cross) =>
            {
                role.outfit_presets[o.preset_index as usize] = *o
            }
            Choice::Switch(i)
                if role
                    .outfit_presets
                    .get(*i as usize)
                    .is_some_and(|o| self.valid(&bag, cid, o, cross)) =>
            {
                role.in_use_outfit_preset_index = *i
            }
            Choice::Hide(Some(h))
                if (role.in_use_outfit_preset_index as usize) < role.outfit_presets.len() =>
            {
                role.outfit_presets[role.in_use_outfit_preset_index as usize].outfit_hide_info =
                    Some(*h)
            }
            Choice::Appearance(Some(a)) => {
                let original = role.character_appearance.unwrap_or_default();
                let mut issued: Vec<i64> = tools(&original)
                    .into_iter()
                    .filter(|(id, _, seed)| *id != 0 && id == seed)
                    .map(|(id, _, _)| i64::from(id))
                    .collect();
                if original.umbrella_id == 4050 {
                    issued.push(4050)
                }
                let saved: Vec<i64> =
                    sqlx::query_scalar("SELECT item FROM of_native_wardrobe_starter WHERE uid=$1")
                        .bind(uid)
                        .fetch_all(&mut *tx)
                        .await?;
                let legacy = saved.iter().chain(&issued).map(|n| *n as u32).collect();
                if !self.appearance(&bag, &legacy, a) {
                    return choice.reply(p, packet, cid, 3);
                }
                let fields = (a.badge != 0) as usize
                    + (a.umbrella_id != 0) as usize
                    + tools(a).into_iter().filter(|(id, _, _)| *id != 0).count();
                let next = if fields == 1 {
                    let mut v = original;
                    v.merge(a.encode_to_vec().as_slice())?;
                    v
                } else {
                    *a
                };
                // The picker can reselect the displayed rod after the hand was
                // switched to another copy. A full outfit replay is not a selection.
                let rod = next.fishing_rod_instance_id;
                let picked = fields == 1 && a.fishing_rod_instance_id != 0;
                if rod != 0
                    && rod != role.gather_weapon
                    && (picked || rod != original.fishing_rod_instance_id)
                    && self.owns_tool(&bag, role.gather_weapon, 18)
                    && self.owns_tool(&bag, rod, 18)
                {
                    role.gather_weapon = rod;
                }
                if next == original && role.gather_weapon == previous.gather_weapon {
                    return choice.reply(p, packet, cid, 1);
                }
                role.character_appearance = Some(next);
                if cid==lead && next.badge!=original.badge{sqlx::query("UPDATE of_native_players SET team_leader_badge=$2 WHERE uid=$1").bind(uid).bind(i64::from(next.badge)).execute(&mut *tx).await?;}
                if next != original && !issued.is_empty() {
                    sqlx::query("INSERT INTO of_native_wardrobe_starter SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(issued).execute(&mut *tx).await?;
                }
            }
            _ => return choice.reply(p, packet, cid, 3),
        }
        let equipment = matches!(choice, Choice::Appearance(_));
        let event = if equipment
            && lead == cid
            && role.character_appearance != previous.character_appearance
        {
            Some(143)
        } else if !equipment && worn(&previous) != worn(&role) {
            Some(127)
        } else {
            None
        };
        let mut frames = vec![];
        if equipment
            && role.character_appearance.is_some_and(|a| {
                a.umbrella_id != 0
                    && a.umbrella_id
                        != previous
                            .character_appearance
                            .unwrap_or_default()
                            .umbrella_id
            })
        {
            frames.extend(
                crate::progress::increment_with_params(
                    &mut tx,
                    uid,
                    144,
                    &[2],
                    crate::progress::Audience::Newcomer,
                )
                .await?,
            );
        }
        frames.extend(if let Some(event) = event {
            crate::progress::increment(&mut tx, uid, event, crate::progress::Audience::Newcomer)
                .await?
        } else {
            vec![]
        });
        sqlx::query("INSERT INTO of_native_econ_characters VALUES($1,$2,$3) ON CONFLICT(uid,character_id) DO UPDATE SET payload=excluded.payload").bind(uid).bind(i64::from(cid)).bind(role.encode_to_vec()).execute(&mut *tx).await?;
        main.team = Some(pb::Team {
            char1: cid,
            ..Default::default()
        });
        let hand_changed = previous.gather_weapon != role.gather_weapon;
        main.characters = vec![role];
        let fresh = Scene::appearance(&main, &bag.into_values().collect::<Vec<_>>())
            .team
            .and_then(|t| t.char1)
            .context("missing wardrobe actor")?;
        let mut resident_change = None;
        if !equipment {
            let resident: Option<Vec<u8>> = sqlx::query_scalar(
                "SELECT data FROM of_native_home_residents WHERE owner=$1 AND character=$2",
            )
            .bind(uid)
            .bind(i64::from(cid))
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(raw) = resident {
                let mut value = pb::ScenePlacedCharacter::decode(raw.as_slice())?;
                value.outfit_preset = fresh.outfit_preset.clone();
                sqlx::query(
                    "UPDATE of_native_home_residents SET data=$3 WHERE owner=$1 AND character=$2",
                )
                .bind(uid)
                .bind(i64::from(cid))
                .bind(value.encode_to_vec())
                .execute(&mut *tx)
                .await?;
                resident_change = Some(value);
            }
        }
        tx.commit().await?;
        if let Some(value) = resident_change {
            scene.patch_garden((9999, p.player.uid), &[], |data| {
                if let Some(actor) = data.placed_characters.iter_mut().find(|r| r.character_id == cid) {
                    actor.outfit_preset = value.outfit_preset;
                }
            });
        }
        for (id, raw) in frames {
            p.send(id, 0, raw.into())?;
        }
        if scene.location(p).is_some() {
            scene.update_equipment_view(p, if equipment { 6 } else { 4 }, equipment, |view| {
                let Some(t) = view.team.as_mut() else {
                    return false;
                };
                for member in [&mut t.char1, &mut t.char2, &mut t.char3]
                    .into_iter()
                    .flatten()
                {
                    if member.char_id == cid {
                        if equipment {
                            if hand_changed {
                                member.gather_weapon = fresh.gather_weapon;
                            }
                            member.character_appearance = fresh.character_appearance
                        } else {
                            member.outfit_preset = fresh.outfit_preset.clone()
                        }
                        return true;
                    }
                }
                !equipment
            })?
        }
        choice.reply(p, packet, cid, 1)
    }
}

#[test]
fn restored_body_keeps_its_issued_outfit_after_cross_dress_expires() {
    let mut catalog = Catalog::default();
    catalog.add_character(&serde_json::json!({"i_d": 102004, "new_sex_type": 1}));
    let mut bag = Bag::new();
    for (id, part, wearer) in [(4012021, 0, 0), (4012022, 1, 102002), (4012023, 2, 0), (4200013, 2, 0)] {
        catalog.fashion.insert(id, (part, 2, wearer));
        catalog.fashion_sex.insert(id, 2);
        let item = Scene::starter_inventory(true)
            .iter()
            .find(|d| d.main_item.as_ref().is_some_and(|i| i.item_id == id))
            .unwrap();
        bag.insert((false, id), item.clone());
    }
    let mut c = pb::PlayerMainDataRsp::decode(INTRO)
        .unwrap()
        .characters
        .into_iter()
        .find(|c| c.character_id == 102004)
        .unwrap();
    let issued = c.outfit_presets[0];
    assert!(catalog.valid(&bag, c.character_id, &issued, false));
    assert!(!catalog.reset_cross_dress(&mut c, 1));
    c.outfit_presets[0].clothes = 4200013;
    assert!(!catalog.valid(&bag, c.character_id, &c.outfit_presets[0], false));
    assert!(catalog.valid(&bag, c.character_id, &c.outfit_presets[0], true));
    c.outfit_presets[0].hair_dye_scheme_index = 1;
    c.outfit_presets[0].clothes_dye_scheme_index = 1;
    assert!(catalog.reset_cross_dress(&mut c, 1));
    assert_eq!(c.outfit_presets[0], pb::OutfitPreset { hair_dye_scheme_index: 1, ..issued });
    bag.remove(&(false, issued.hair));
    assert!(!catalog.valid(&bag, c.character_id, &issued, false));
}
