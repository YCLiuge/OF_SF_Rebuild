use super::{catalog, decode, equipment, grants::delta, invalid, seed, Tx, OK};
use crate::proto::{
    item_info::Item, Inscription, ItemDetail, ItemInfo, Outfit, OutfitDyeScheme, PackNotice,
    PosterInstance,
};
use prost::Message;
use std::collections::{BTreeMap as Map, BTreeSet as Set};

/// Native typed inventory changes, scoped to one locked player and one outer transaction.
pub(crate) struct Trade {
    full_save: bool,
    rows: Map<u32, ItemDetail>,
    dirty: Set<u32>,
    prayer_deltas: Map<u32, i64>,
    instances: Vec<(i64, ItemDetail)>,
    pack: Vec<ItemDetail>,
    pub high: i64,
    initial_high: i64,
    treasure_fields: i32,
    discovered: Set<i64>,
}
pub(super) async fn instance_high(tx: &mut Tx<'_>, uid: i64) -> Result<i64, sqlx::Error> {
    Ok(allocator(tx, uid).await?.0)
}
pub(super) async fn allocator(tx: &mut Tx<'_>, uid: i64) -> Result<(i64, i32), sqlx::Error> {
    let (high, fields, _) = allocation_state(tx, uid, false).await?;
    Ok((high, fields))
}

async fn allocation_state(tx: &mut Tx<'_>, uid: i64, check_full: bool) -> Result<(i64, i32, bool), sqlx::Error> {
    sqlx::query_as("SELECT greatest(coalesce((SELECT high FROM of_native_econ_instance_watermark WHERE uid=$1),0),
          coalesce((SELECT item_key FROM of_native_econ_items WHERE uid=$1 AND instance AND item_key NOT IN(1001001,1002001,1003001,1004001,1005001,1006001) ORDER BY item_key DESC LIMIT 1),0),
          coalesce((SELECT item_key FROM of_native_econ_starter_items WHERE version=(SELECT version FROM of_native_econ_roots WHERE uid=$1) AND instance AND item_key NOT IN(1001001,1002001,1003001,1004001,1005001,1006001) ORDER BY item_key DESC LIMIT 1),0)),
          treasure_fields | CASE WHEN scene BETWEEN 2 AND 5 THEN 1 << scene ELSE 0 END,
          CASE WHEN $2 THEN EXISTS(SELECT FROM of_native_permanent_codes WHERE uid=$1 AND code='OFFULLSAVE')
               ELSE false END FROM of_native_players WHERE uid=$1")
        .bind(uid).bind(check_full).fetch_one(&mut **tx).await
}
pub(super) fn rolled_instance(id: u32, key: u32, level: Option<u32>) -> Result<ItemDetail, i32> {
    let t = catalog::get().map_err(|_| 12)?.items.get(&id).ok_or(12)?;
    if t.tag != 5 {
        return equipment::get().map_err(|_| 12)?.roll(id, key, level);
    }
    Ok(ItemDetail {
        extra_quality: t.quality,
        main_item: Some(ItemInfo {
            item_id: id,
            item_tag: 5,
            item: Some(Item::Poster(PosterInstance {
                poster_id: id,
                instance_id: key,
                star: 1,
                ..Default::default()
            })),
            ..Default::default()
        }),
        ..Default::default()
    })
}
/// Reserve native UUIDs and roll attributes for unopened temporary inventory.
/// The caller holds the player lock and persists the resulting chest in this transaction.
pub(crate) async fn reserve_gear(
    tx: &mut Tx<'_>,
    uid: i64,
    picks: &[(u32, Option<u32>)],
) -> Result<Result<Vec<ItemDetail>, i32>, sqlx::Error> {
    let mut high = instance_high(tx, uid).await?;
    let mut items = Vec::with_capacity(picks.len());
    let rules = catalog::get()?;
    for &(id, level) in picks {
        if !rules.items.get(&id).is_some_and(|v| matches!(v.tag, 2 | 3)) {
            return Ok(Err(12));
        }
        let key = match equipment::next_id(&mut high) {
            Ok(key) => key,
            Err(code) => return Ok(Err(code)),
        };
        match equipment::get()?.roll(id, key, level) {
            Ok(d) => items.push(d),
            Err(code) => return Ok(Err(code)),
        }
    }
    if !items.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,EXCLUDED.high)")
            .bind(uid).bind(high).execute(&mut **tx).await?;
    }
    Ok(Ok(items))
}
impl Trade {
    /// The original full-warehouse reward replaces malformed old blessing-tree
    /// stacks only when their authored template is a typed outfit/inscription.
    pub(super) fn repair_collection_type(&mut self,id:u32){
        self.rows.remove(&id);
    }
    pub(super) fn grant_pet(&mut self,id:u32,stamp:i64)->Result<(),i32>{
        let rule=catalog::get().map_err(|_|12)?.items.get(&id).filter(|r|r.tag==56).ok_or(12)?;
        let key=equipment::next_id(&mut self.high)?;
        let pet=super::pets::roll(id,key,rule.quality,stamp)?;
        self.discovered.insert(i64::from(id));self.instances.push((i64::from(key),pet.clone()));self.pack.push(pet);
        Ok(())
    }
    pub fn current(&self, id: u32) -> Option<&ItemDetail> {
        self.rows.get(&id)
    }
    /// An outfit is an owned object, never a quantity in a BaseItem stack.
    pub(super) fn outfit(&self, id: u32) -> Option<&Outfit> {
        let main = self.current(id)?.main_item.as_ref()?;
        match main.item.as_ref()? {
            Item::Outfit(o) if main.item_id == id && o.outfit_id == id => Some(o),
            _ => None,
        }
    }

    /// Edit the loaded copy so the inventory write and PackNotice stay atomic
    /// with the rest of this trade. Never create ownership through this path.
    pub(super) fn outfit_mut(&mut self, id: u32) -> Result<&mut Outfit, i32> {
        let main = self
            .rows
            .get_mut(&id)
            .and_then(|d| d.main_item.as_mut())
            .ok_or(1404)?;
        let Some(Item::Outfit(o)) = main.item.as_mut() else {
            return Err(1404);
        };
        if main.item_id != id || o.outfit_id != id {
            return Err(1404);
        }
        self.dirty.insert(id);
        self.discovered.insert(i64::from(id));
        Ok(o)
    }

    pub fn balance(&self, id: u32) -> i64 {
        match self
            .rows
            .get(&id)
            .and_then(|d| d.main_item.as_ref())
            .and_then(|m| m.item.as_ref())
        {
            Some(Item::BaseItem(b)) => b.num,
            _ => 0,
        }
    }
    pub fn grant_many(
        &mut self,
        id: u32,
        quantity: i64,
        level: Option<u32>,
    ) -> Result<Vec<ItemDetail>, i32> {
        if quantity <= 0 {
            return Err(12);
        }
        let t = catalog::get().map_err(|_| 12)?.items.get(&id).ok_or(12)?;
        if matches!(t.tag, 2 | 3 | 5 | 53) {
            let mut result = Vec::new();
            let mut body = 0usize;
            for _ in 0..quantity {
                let d = self.grant(id, level)?;
                let len = d.encoded_len();
                body += 1 + prost::length_delimiter_len(len) + len;
                if body > crate::wire::MAX_BODY {
                    return Err(1350);
                }
                result.push(d);
            }
            Ok(result)
        } else if t.tag == 17 {
            let copies = u32::try_from(quantity).unwrap_or(u32::MAX);
            Ok(vec![self.grant_inscription(id, copies, t.quality)?])
        } else if t.tag == 21 {
            Ok(vec![self.grant(id, level)?])
        } else {
            let mut d = self.change(id, quantity)?;
            d.extra_quality = t.quality;
            Ok(vec![d])
        }
    }
    pub async fn load(tx: &mut Tx<'_>, uid: i64, keys: &[i64]) -> Result<Self, sqlx::Error> {
        if keys.contains(&10) {
            super::recovery::settle_vitality(tx, uid).await?;
        }
        Self::load_raw(tx, uid, keys).await
    }
    pub(super) async fn load_raw(
        tx: &mut Tx<'_>,
        uid: i64,
        keys: &[i64],
    ) -> Result<Self, sqlx::Error> {
        let rows:Vec<(i64,Vec<u8>)>=sqlx::query_as("SELECT item_key,payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=ANY($2)").bind(uid).bind(keys).fetch_all(&mut **tx).await?;
        let mut items = Map::new();
        for (id, p) in rows {
            items.insert(id as u32, decode(&p)?);
        }
        let gear = equipment::get()?;
        let check_full = keys.iter().any(|&id| u32::try_from(id).ok()
            .and_then(|id| gear.inscription_cap(id)).is_some());
        let (high, treasure_fields, full_save) = allocation_state(tx, uid, check_full).await?;
        Ok(Self {
            full_save,
            rows: items,
            dirty: Set::new(),
            prayer_deltas: Map::new(),
            instances: vec![],
            pack: vec![],
            high,
            initial_high: high,
            treasure_fields,
            discovered: Set::new(),
        })
    }
    pub fn change(&mut self, id: u32, n: i64) -> Result<ItemDetail, i32> {
        self.change_bounded(id,n,i64::from(u32::MAX))
    }
    pub(super) fn change_i64(&mut self,id:u32,n:i64)->Result<ItemDetail,i32>{
        self.change_bounded(id,n,i64::MAX)
    }
    fn change_bounded(&mut self,id:u32,n:i64,maximum:i64)->Result<ItemDetail,i32>{
        let rule = catalog::get().map_err(|_| 12)?.items.get(&id).ok_or(12)?;
        if matches!(rule.tag, 2 | 3 | 5 | 7 | 17 | 21 | 53 | 56) {
            return Err(12);
        }
        let d = self
            .rows
            .entry(id)
            .or_insert_with(|| delta(id, 0, rule.tag, rule.quality));
        let m = d.main_item.as_mut().ok_or(12)?;
        let Some(Item::BaseItem(b)) = m.item.as_mut() else {
            return Err(12);
        };
        let after = b.num.checked_add(n).ok_or(1350)?;
        if after < 0 {
            return Err(13);
        }
        if after > maximum {
            return Err(1350);
        }
        b.num = after;
        if matches!(id, 10 | 11 | 101 | 124 | 6019 | 6030 | 6053) {
            *self.prayer_deltas.entry(id).or_default() += n;
        }
        self.dirty.insert(id);
        if after > 0 {
            self.discovered.insert(i64::from(id));
        }
        let mut result = m.clone();
        if let Some(Item::BaseItem(b)) = result.item.as_mut() {
            b.num = n
        }
        Ok(ItemDetail {
            main_item: Some(result),
            ..Default::default()
        })
    }
    pub fn grant(&mut self, id: u32, level: Option<u32>) -> Result<ItemDetail, i32> {
        let t = catalog::get().map_err(|_| 12)?.items.get(&id).ok_or(12)?;
        self.discovered.insert(i64::from(id));
        match t.tag {
            2 | 3 | 5 | 53 => {
                let key = equipment::next_id(&mut self.high)?;
                let d = if t.tag == 53 {
                    super::treasure::roll(id, key, t.quality, self.treasure_fields)?
                } else {
                    rolled_instance(id, key, level)?
                };
                self.instances.push((i64::from(key), d.clone()));
                self.pack.push(d.clone());
                Ok(d)
            }
            17 => self.grant_inscription(id, 1, t.quality),
            21 => {
                if let Some(d) = self.rows.get(&id) {
                    return match d.main_item.as_ref().and_then(|m| m.item.as_ref()) {
                        Some(Item::Outfit(_)) => Ok(d.clone()),
                        _ => Err(12),
                    };
                }
                let item = Item::Outfit(Outfit {
                    outfit_id: id,
                    dye_schemes: vec![OutfitDyeScheme {
                        is_un_lock: true,
                        ..Default::default()
                    }],
                });
                let d = ItemDetail {
                    extra_quality: t.quality,
                    main_item: Some(ItemInfo {
                        item_id: id,
                        item_tag: t.tag,
                        item: Some(item),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                self.rows.insert(id, d.clone());
                self.dirty.insert(id);
                Ok(d)
            }
            _ => self.change(id, 1),
        }
    }
    // The inventory stores one record per inscription. Copies change only
    // its level. Keep the weapon link, custom fields and any higher mod level.
    fn grant_inscription(&mut self, id: u32, copies: u32, quality: u32) -> Result<ItemDetail, i32> {
        let cap = equipment::get().map_err(|_| 12)?.inscription_cap(id).unwrap_or(1);
        self.discovered.insert(i64::from(id));
        let d = self.rows.entry(id).or_insert_with(|| ItemDetail {
            extra_quality: quality,
            main_item: Some(ItemInfo {
                item_id: id,
                item_tag: 17,
                item: Some(Item::Inscription(Inscription {
                    inscription_id: id,
                    ..Default::default()
                })),
                ..Default::default()
            }),
            ..Default::default()
        });
        let Some(Item::Inscription(rune)) = d.main_item.as_mut().and_then(|m| m.item.as_mut()) else {
            return Err(12);
        };
        if rune.inscription_id != id {
            return Err(12);
        }
        let target = if self.full_save { cap } else { rune.level.saturating_add(copies).min(cap) };
        if target > rune.level {
            rune.level = target;
            self.dirty.insert(id);
        }
        Ok(d.clone())
    }

    pub(super) fn maximize_owned_inscriptions(&mut self) -> Result<bool, sqlx::Error> {
        let rules = equipment::get()?;
        for (&id, d) in &mut self.rows {
            let Some(Item::Inscription(rune)) = d.main_item.as_mut().and_then(|m| m.item.as_mut()) else {
                continue;
            };
            if let Some(cap) = rules.inscription_cap(id).filter(|&cap| rune.inscription_id == id && rune.level < cap) {
                rune.level = cap;
                self.dirty.insert(id);
            }
        }
        Ok(!self.dirty.is_empty())
    }

    pub async fn save(self, tx: &mut Tx<'_>, uid: i64) -> Result<PackNotice, sqlx::Error> {
        let mut keys = vec![];
        let mut kinds = vec![];
        let mut bytes = vec![];
        let mut pack = self.pack;
        for (key, d) in self.instances {
            keys.push(key);
            kinds.push(true);
            bytes.push(d.encode_to_vec());
        }
        for key in self.dirty {
            let d = &self.rows[&key];
            keys.push(i64::from(key));
            kinds.push(false);
            bytes.push(d.encode_to_vec());
            pack.push(d.clone());
        }
        sqlx::query("INSERT INTO of_native_econ_items(uid,item_key,instance,payload) SELECT $1,* FROM unnest($2::bigint[],$3::boolean[],$4::bytea[]) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload").bind(uid).bind(keys).bind(kinds).bind(bytes).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO of_native_econ_owned SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(self.discovered.into_iter().collect::<Vec<_>>()).execute(&mut **tx).await?;
        super::recovery::note(tx, uid, &pack).await?;
        super::prayer::wallet_events(tx, uid, self.prayer_deltas.into_iter()).await?;
        if self.initial_high != self.high {
            sqlx::query("INSERT INTO of_native_econ_instance_watermark VALUES($1,$2) ON CONFLICT(uid) DO UPDATE SET high=greatest(of_native_econ_instance_watermark.high,EXCLUDED.high)").bind(uid).bind(self.high).execute(&mut **tx).await?;
        }
        Ok(PackNotice {
            status: OK,
            items: pack,
            ..Default::default()
        })
    }
}
pub(super) async fn owned(tx: &mut Tx<'_>, uid: i64) -> Result<Set<u32>, sqlx::Error> {
    let root: Option<String> =
        sqlx::query_scalar("SELECT version FROM of_native_econ_roots WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let saved: Vec<i64> = sqlx::query_scalar("SELECT item FROM of_native_econ_owned WHERE uid=$1")
        .bind(uid)
        .fetch_all(&mut **tx)
        .await?;
    let mut out: Set<_> = saved.into_iter().map(|id| id as u32).collect();
    if root.as_deref() == Some(seed::starter_version()?) {
        out.extend(seed::starter_owned());
    } else if let Some(version) = root {
        let rows: Vec<Vec<u8>> =
            sqlx::query_scalar("SELECT payload FROM of_native_econ_starter_items WHERE version=$1")
                .bind(version)
                .fetch_all(&mut **tx)
                .await?;
        for b in rows {
            out.extend(seed::positive(&decode::<ItemDetail>(&b)?));
        }
    }
    if out.contains(&0) {
        return Err(invalid("invalid discovered template"));
    }
    Ok(out)
}
