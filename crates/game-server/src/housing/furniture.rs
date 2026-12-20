use super::*;
use super::layout::Edit;
struct Notice {
    id: u32,
    item: u32,
    body: Bytes,
    exclude_sender: bool,
}
struct ResultFrame {
    status: i32,
    body: Bytes,
    bag: Option<pb::ItemDetail>,
    notice: Option<Notice>,
    edit: Option<Edit>,
    // A removed, moved or converted furniture object retires all old seats.
    retired: Option<(i64, u32)>,
    progress: Vec<(u32, Vec<u8>)>,
}
impl ResultFrame {
    fn id(msg: u32, status: i32, fid: i64) -> Self {
        let body = match msg {
            1683 => pb::TakeOutFurnitureRsp {
                status,
                furniture_id: fid,
                ..Default::default()
            }
            .encode_to_vec(),
            2507 => pb::HandingFurnitureRsp {
                status,
                furniture_id: fid,
            }
            .encode_to_vec(),
            2509 => pb::TakeOutHandingFurnitureRsp {
                status,
                furniture_id: fid,
            }
            .encode_to_vec(),
            _ => pb::PlaceFurnitureRsp {
                status,
                ..Default::default()
            }
            .encode_to_vec(),
        };
        Self {
            status,
            body: body.into(),
            bag: None,
            notice: None,
            edit: None,
            retired: None,
            progress: Vec::new(),
        }
    }
}
pub(crate) fn absent(i: u32) -> bool {
    (5046031..=5046114).contains(&i) && (1..=4).contains(&(i % 10))
}
pub(crate) async fn adjust(
    tx: &mut Tx<'_>,
    uid: i64,
    item: u32,
    n: i64,
) -> Result<Option<pb::ItemDetail>> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2").bind(uid).bind(i64::from(item)).fetch_optional(&mut **tx).await?;
    let Some(raw) = raw else {
        if n < 0 {
            return Ok(None);
        }
        let (items, _) = crate::economy::story_grant(tx, uid, &[(item, n)], false).await?;
        return Ok(items.into_iter().next());
    };
    let mut d = pb::ItemDetail::decode(raw.as_slice())?;
    let Some(m) = d.main_item.as_mut() else {
        return Ok(None);
    };
    if m.item_tag != pb::EBagItemTag::Furniture as i32 {
        return Ok(None);
    }
    let Some(pb::item_info::Item::BaseItem(b)) = m.item.as_mut() else {
        return Ok(None);
    };
    let Some(next) = b.num.checked_add(n).filter(|n| *n >= 0) else {
        return Ok(None);
    };
    b.num = next;
    sqlx::query("INSERT INTO of_native_econ_items(uid,instance,item_key,payload) VALUES($1,false,$2,$3) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=EXCLUDED.payload")
        .bind(uid).bind(i64::from(item)).bind(d.encode_to_vec()).execute(&mut **tx).await?;
    Ok(Some(d))
}
pub(crate) async fn next(tx: &mut Tx<'_>, room: i64) -> Result<i64> {
    loop {
        let fid: i64 = sqlx::query_scalar("SELECT nextval('of_native_home_fids')")
            .fetch_one(&mut **tx)
            .await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_home_furniture WHERE room=$1 AND fid=$2) OR EXISTS(SELECT FROM of_native_home_hand WHERE fid=$2)").bind(room).bind(fid).fetch_one(&mut **tx).await?;
        if !exists {
            return Ok(fid);
        }
    }
}
pub(super) async fn occupied(tx: &mut Tx<'_>, uid: i64) -> Result<HashMap<u32, i64>> {
    let rows:Vec<(i64,i64)>=sqlx::query_as("SELECT item,count(*) FROM (SELECT item FROM of_native_home_furniture WHERE player=$1 UNION ALL SELECT item FROM of_native_home_hand WHERE player=$1) occupied GROUP BY item").bind(uid).fetch_all(&mut **tx).await?;
    Ok(rows.into_iter().map(|(k, n)| (k as u32, n)).collect())
}

pub(super) fn release_notice(peer: &Peer, item: u32, count: i64) -> Result<()> {
    send(peer, 2312, 0, pb::FurnitureItemChangeNotice {
        status: 1,
        furniture_item_info: Some(pb::BaseItem { item_id: item, num: count }),
    })
}

pub(super) async fn public_count(tx: &mut Tx<'_>, uid: i64, key: Key) -> Result<i64> {
    let rules = crate::management::rules::active();
    if rules.public_furniture_scope == "realm" {
        return Ok(sqlx::query_scalar("SELECT count(*) FROM of_native_home_furniture WHERE player=$1 AND
            (room BETWEEN $2 AND $3 OR room BETWEEN $4 AND $5)")
            .bind(uid).bind(i64::from(rules.public_min)).bind(i64::from(rules.public_max))
            .bind(furniture_room((LIVE_STAGE,rules.public_min))).bind(furniture_room((LIVE_STAGE,rules.public_max)))
            .fetch_one(&mut **tx).await?);
    }
    Ok(sqlx::query_scalar("SELECT count(*) FROM of_native_home_furniture WHERE player=$1 AND room=$2")
        .bind(uid).bind(furniture_room(key)).fetch_one(&mut **tx).await?)
}

pub(super) async fn room_points(tx: &mut Tx<'_>, key: Key) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT coalesce(sum(points),0) FROM of_native_home_furniture WHERE room=$1")
        .bind(furniture_room(key))
        .fetch_one(&mut **tx)
        .await?)
}
impl Housing {
    pub(super) async fn furniture_action(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let msg = packet.msg_id;
        let uid = i64::from(p.player.uid);
        let ch = furniture_room(key);
        let mut tx = Self::begin(db).await?;
        if !furniture_scene(key.0) || (key.0 == LIVE_STAGE && private(key.1)) {
            return Ok(p.send(
                msg + 1,
                packet.packet_id,
                ResultFrame::id(msg, if msg == 1683 { 1706 } else { 3 }, 0).body,
            )?);
        }
        Self::db_gate(&mut tx, ch).await?;
        Self::actor(&mut tx, p).await?;
        if packet.packet_id != 0 {
            let found:Option<Vec<u8>>=sqlx::query_scalar("SELECT response FROM of_native_home_receipts WHERE player=$1 AND epoch=$2 AND room=$3 AND msg=$4 AND packet=$5 AND request=$6").bind(uid).bind(p.player.epoch).bind(ch).bind(msg as i32).bind(i64::from(packet.packet_id)).bind(&packet.body[..]).fetch_optional(&mut *tx).await?;
            if let Some(body) = found {
                Self::commit(tx).await?;
                return Ok(p.send(msg + 1, packet.packet_id, body.into())?);
            }
        }
        let held: Option<(i64, i64)> =
            sqlx::query_as("SELECT fid,item FROM of_native_home_hand WHERE player=$1")
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await?;
        let mut cleared = Vec::new();
        let mut release = None;
        let mut r = match msg {
            2507 => {
                let item = pb::HandingFurnitureReq::decode(packet.body.clone())?.item_id;
                if absent(item) || !p.furniture_view.allows(item) {
                    ResultFrame::id(msg, 12, 0)
                } else if let Some((fid, v)) = held {
                    if i64::from(item) == v {
                        ResultFrame::id(msg, 1, fid)
                    } else {
                        ResultFrame::id(msg, 1521, 0)
                    }
                } else if let Some(bag) = adjust(&mut tx, uid, item, -1).await? {
                    let fid = next(&mut tx, ch).await?;
                    sqlx::query(
                        "INSERT INTO of_native_home_hand(player,fid,item,room) VALUES($1,$2,$3,$4)",
                    )
                    .bind(uid)
                    .bind(fid)
                    .bind(i64::from(item))
                    .bind(ch)
                    .execute(&mut *tx)
                    .await?;
                    let mut r = ResultFrame::id(msg, 1, fid);
                    r.bag = Some(bag);
                    r.edit = Some(Edit::Hold { fid, item });
                    r
                } else {
                    ResultFrame::id(msg, 13, 0)
                }
            }
            2509 => {
                let fid = pb::TakeOutHandingFurnitureReq::decode(packet.body.clone())?.furniture_id;
                if let Some((_, item)) = held.filter(|(h, _)| *h == fid) {
                    sqlx::query("DELETE FROM of_native_home_hand WHERE player=$1")
                        .bind(uid)
                        .execute(&mut *tx)
                        .await?;
                    let mut r = ResultFrame::id(msg, 1, fid);
                    r.retired = Some((fid, item as u32));
                    r.edit = Some(Edit::Cancel(fid));
                    r.bag = Some(adjust(&mut tx, uid, item as u32, 1).await?
                        .context("held furniture has no refundable stack")?);
                    r
                } else {
                    ResultFrame::id(msg, 1706, 0)
                }
            }
            1683 => {
                let req = pb::TakeOutFurnitureReq::decode(packet.body.clone())?;
                let saved: Option<(i64, i32)> = sqlx::query_as(
                    "SELECT item,points FROM of_native_home_furniture WHERE room=$1 AND player=$2 AND fid=$3"
                ).bind(ch).bind(uid).bind(req.furniture_id).fetch_optional(&mut *tx).await?;
                if let Some((item, points)) = saved {
                    if !req.is_put_in_package && !p.furniture_view.allows(item as u32) {
                        ResultFrame::id(msg, 12, 0)
                    } else if !req.is_put_in_package && held.is_some() {
                        ResultFrame::id(msg, 1521, 0)
                    } else {
                        let mut r = ResultFrame::id(msg, 1, req.furniture_id);
                        sqlx::query(
                            "DELETE FROM of_native_home_furniture WHERE room=$1 AND fid=$2",
                        )
                        .bind(ch)
                        .bind(req.furniture_id)
                        .execute(&mut *tx)
                        .await?;
                        r.retired = Some((req.furniture_id, item as u32));
                        r.edit = Some(Edit::Remove {
                            fid: req.furniture_id,
                            points: points as u32,
                            held: (!req.is_put_in_package).then_some(item as u32),
                        });
                        if uid == ch {
                            cleared=sqlx::query_scalar::<_,i64>("DELETE FROM of_native_home_residents WHERE owner=$1 AND fid=$2 RETURNING character").bind(uid).bind(req.furniture_id).fetch_all(&mut *tx).await?;
                        }
                        if req.is_put_in_package {
                            release = Some(item as u32);
                            r.bag = Some(adjust(&mut tx, uid, item as u32, 1).await?
                                .context("placed furniture has no refundable stack")?);
                        } else {
                            sqlx::query("INSERT INTO of_native_home_hand(player,fid,item,room) VALUES($1,$2,$3,$4)")
                                .bind(uid)
                                .bind(req.furniture_id)
                                .bind(item).bind(ch)
                                .execute(&mut *tx)
                                .await?;
                        }
                        r.notice = Some(Notice {
                            id: 1698,
                            item: item as u32,
                            body: pb::SceneGardenFurnitureRemoveNotice {
                                status: 1,
                                furniture_id: req.furniture_id,
                                item_id: item as u32,
                                ..Default::default()
                            }
                            .encode_to_vec()
                            .into(),
                            exclude_sender: !req.is_put_in_package,
                        });
                        r
                    }
                } else {
                    ResultFrame::id(msg, 1706, 0)
                }
            }
            _ => {
                self.place(
                    &mut tx,
                    p,
                    key,
                    pb::PlaceFurnitureReq::decode(packet.body.clone())?,
                    held,
                )
                .await?
            }
        };
        if r.status != 1 {
            tx.rollback().await?;
            return Ok(p.send(msg + 1, packet.packet_id, r.body)?);
        }
        if let Some(b) = r.bag.as_mut().and_then(|v| v.main_item.as_mut()) {
            let counts = occupied(&mut tx, uid).await?;
            if let Some(pb::item_info::Item::BaseItem(v)) = b.item.as_mut() {
                v.num += counts.get(&b.item_id).copied().unwrap_or(0);
            }
        }
        if packet.packet_id != 0 {
            sqlx::query("INSERT INTO of_native_home_receipts VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(player,epoch,room,msg,packet) DO UPDATE SET request=EXCLUDED.request,response=EXCLUDED.response").bind(uid).bind(p.player.epoch).bind(ch).bind(msg as i32).bind(i64::from(packet.packet_id)).bind(&packet.body[..]).bind(&r.body[..]).execute(&mut *tx).await?;
        }
        // A repeated placement or hold can have a fresh request number.
        // Only successful requests reach here, so an existing hand on 2507
        // already matched the requested item. Keep its receipt and reply.
        let Some(edit) = r.edit else {
            Self::commit(tx).await?;
            crate::telemetry::action_repeat(p.player.uid, msg);
            return Ok(p.send(msg + 1, packet.packet_id, r.body)?);
        };
        let active = match edit {
            Edit::Cancel(_) | Edit::Remove { held: None, .. } => Self::public_active(&mut tx, key).await?,
            _ => !private(key.1),
        };
        Self::commit(tx).await?;
        self.mark_room(key, active);
        let handles = r.retired.map(|(fid, item)| self.seats.handles(fid, item)).unwrap_or_default();
        s.patch_garden(key, &handles, |data| {
            let garden = data.scene_garden_data.get_or_insert_with(Default::default);
            edit.apply(garden, key.1, p.player.uid);
            if !cleared.is_empty() {
                data.placed_characters.retain(|c| !cleared.contains(&i64::from(c.character_id)));
            }
        });
        for cid in cleared {
            residents::recall_notice(s, p, key, cid as u32);
        }
        if let Some((fid, 5044010)) = r.retired.filter(|_| msg == 1683) {
            s.remove_board(key, fid);
        }
        self.activity.lock().unwrap().insert(p.player.uid, key);
        // The commit is already visible. A closing owner must not suppress
        // the observer notice. Keep the owner's reply before the live update.
        let delivered = (|| -> Result<()> {
            if let Some(bag) = r.bag {
                send(p, 1400, 0, pb::PackNotice {
                    status: 1, items: vec![bag], ..Default::default()
                })?;
            }
            if let Some(item) = release {
                release_notice(p, item, 1)?;
            }
            for (id, body) in r.progress {
                p.send(id, 0, body.into())?;
            }
            Ok(p.send(msg + 1, packet.packet_id, r.body)?)
        })();
        if let Some(n) = r.notice {
            s.publish_furniture(key, n.id, n.item, n.body, n.exclude_sender.then_some(p.player.uid))
        }
        delivered
    }
    async fn place(
        &self,
        tx: &mut Tx<'_>,
        p: &Peer,
        key: Key,
        req: pb::PlaceFurnitureReq,
        held: Option<(i64, i64)>,
    ) -> Result<ResultFrame> {
        let uid = i64::from(p.player.uid);
        let ch = furniture_room(key);
        let item = req.furniture_item_id;
        let fail = |code| Ok(ResultFrame::id(1681, code, 0));
        if req.furniture_id < 0 || item == 0 {
            return fail(3);
        }
        if absent(item) || !p.furniture_view.allows(item) {
            return fail(12);
        }
        let Some(&points) = self.furniture.get(&item) else {
            return fail(13);
        };
        let fid = if req.furniture_id > 0 {
            req.furniture_id
        } else if let Some((fid, _)) = held.filter(|(_, v)| *v == i64::from(item)) {
            fid
        } else {
            next(tx, ch).await?
        };
        // Both the positive furniture alias and any secondary seat controllers
        // must stay distinct from public stage chairs.
        if self.seats.fixed.seats(key, fid).is_some()
            || self.seats.handles(fid, item).into_iter()
                .any(|id| self.seats.fixed.seats(key, id).is_some())
        {
            return fail(1709);
        }
        let other: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM of_native_home_hand WHERE fid=$1 AND player<>$2)",
        )
        .bind(fid)
        .bind(uid)
        .fetch_one(&mut **tx)
        .await?;
        if other {
            return fail(1709);
        }
        let old: Option<(i64, i64)> = sqlx::query_as(
            "SELECT player,item FROM of_native_home_furniture WHERE room=$1 AND fid=$2",
        )
        .bind(ch)
        .bind(fid)
        .fetch_optional(&mut **tx)
        .await?;
        let mut bag = None;
        if let Some((owner, t)) = old {
            if owner != uid || t != i64::from(item) {
                return fail(1709);
            }
        } else {
            if crate::scene::public_channel(key.1) {
                let rules = crate::management::rules::active();
                if public_count(tx, uid, key).await? >= i64::from(rules.public_furniture_limit) {
                    return fail(pb::StatusCode::CantRepeatedPlacedInOtherChannel as i32);
                }
                if let Some(limit) = rules.public_furniture_budget(key) {
                    if room_points(tx, key).await? + i64::from(points) > i64::from(limit) {
                        return fail(pb::StatusCode::FurnitureNumLimit as i32);
                    }
                }
            } else if let Err(status) = self.home_capacity(tx, ch, uid).await?.add(points) {
                return fail(status as i32);
            }
            if let Some((_, v)) = held.filter(|(h, _)| *h == fid) {
                if v != i64::from(item) {
                    return fail(3);
                }
                sqlx::query("DELETE FROM of_native_home_hand WHERE player=$1")
                    .bind(uid)
                    .execute(&mut **tx)
                    .await?;
            } else {
                bag = adjust(tx, uid, item, -1).await?;
                if bag.is_none() {
                    return fail(13);
                }
            }
        }
        let detail = pb::FurnitureDetailsInfo {
            furniture_id: fid,
            furniture_item_id: item,
            layer_num: req.layer_num,
            pos: Some(req.pos.unwrap_or_default()),
            rotation: Some(req.rot.unwrap_or_default()),
        };
        let changed = sqlx::query("INSERT INTO of_native_home_furniture VALUES($1,$2,$3,$4,$5,$6)
            ON CONFLICT(room,fid) DO UPDATE SET data=EXCLUDED.data
            WHERE of_native_home_furniture.data IS DISTINCT FROM EXCLUDED.data")
            .bind(ch).bind(fid).bind(uid).bind(i64::from(item)).bind(points)
            .bind(detail.encode_to_vec()).execute(&mut **tx).await?.rows_affected() != 0;
        Ok(ResultFrame {
            status: 1,
            body: pb::PlaceFurnitureRsp {
                status: 1,
                furniture_details_info: Some(detail),
            }
            .encode_to_vec()
            .into(),
            bag,
            progress: if old.is_none() {
                crate::progress::increment(tx, uid, 129, crate::progress::Audience::Newcomer)
                    .await?
            } else {
                vec![]
            },
            retired: (changed && (old.is_some() || held.is_some_and(|(h, _)| h == fid)))
                .then_some((fid, item)),
            edit: changed.then_some(Edit::Place {
                item: detail,
                added_points: if old.is_none() { points as u32 } else { 0 },
            }),
            notice: changed.then(|| Notice {
                id: 1696,
                item,
                body: pb::SceneGardenFurnitureUpdateNotice {
                    status: 1,
                    furniture_info: Some(detail),
                }
                .encode_to_vec()
                .into(),
                exclude_sender: false,
            }),
        })
    }
}
