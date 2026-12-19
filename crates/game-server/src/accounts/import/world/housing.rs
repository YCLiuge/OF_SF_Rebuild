use super::*;
pub(super) fn validate(c: &Catalog, data: &Value, p: &mut Value, counts: &mut Value) -> Result<()> {
    let Some(src) = data.get("home") else {
        return Ok(());
    };
    let templates: BTreeMap<_, _> = entries(c, "HomeItem", "home_item")
        .iter()
        .filter(|r| r["path"].as_str().is_some_and(|s| !s.is_empty()))
        .map(|r| (at(&r["item_i_d"]), r))
        .collect();
    let mut seen = BTreeSet::new();
    let mut layout = vec![];
    let mut missing = 0;
    for v in rows(src, 5000)? {
        let normalized = if list(v).len() == 7 {
            json!([v[0], v[1], [v[2], v[3], v[4], 0], [0, v[5], 0, 0], v[6]])
        } else {
            v.clone()
        };
        let r = row(&normalized, 5)?;
        let source = number(&r[0], i64::MAX as u64)?;
        if source == 0 || !seen.insert(source) {
            return Err(bad());
        }
        let template = number(&r[1], u32::MAX.into())? as u32;
        vec3(&r[2], true)?;
        vec3(&r[3], true)?;
        number(&r[4], 65535)?;
        if templates.contains_key(&template)
            && c.row("Item", "item", template)
                .is_some_and(|r| r["new_bag_item_tag"] == 34)
        {
            missing += usize::from(crate::housing::missing_model(template));
            layout.push(normalized);
        }
    }
    if !layout.is_empty() {
        counts["家园家具"] = json!(layout.len() - missing);
        if missing > 0 {
            counts["转入仓库的未实装家具"] = json!(missing);
        }
    }
    p["home"] = json!(layout);
    Ok(())
}
fn db_error(e: anyhow::Error) -> super::super::Failure {
    eprintln!("personal home import: {e}");
    super::super::Failure(503, "import_service_unavailable")
}
pub(super) async fn apply(
    c: &Catalog,
    tx: &mut Tx<'_>,
    uid: i64,
    ch: u32,
    p: &Value,
) -> Result<()> {
    let rs = list(&p["home"]);
    if rs.is_empty() {
        return Ok(());
    }
    let mut owned = BTreeMap::new();
    for r in rs {
        *owned.entry(at(&r[1])).or_insert(0i64) += 1;
    }
    for (id, count) in owned {
        let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND NOT instance AND item_key=$2").bind(uid).bind(i64::from(id)).fetch_optional(&mut **tx).await?;
        let available = if let Some(raw) = raw {
            let item = pb::ItemDetail::decode(raw.as_slice()).map_err(|_| bad())?;
            match item.main_item.and_then(|i| i.item) {
                Some(pb::item_info::Item::BaseItem(v)) => v.num,
                _ => return Err(bad()),
            }
        } else {
            0
        };
        let delta = if crate::housing::missing_model(id) {
            (count - available).max(0)
        } else {
            -count.min(available)
        };
        if delta != 0 {
            crate::housing::adjust_inventory(tx, uid, id, delta)
                .await
                .map_err(db_error)?
                .ok_or_else(bad)?;
        }
    }
    let points: BTreeMap<_, _> = entries(c, "HomeItem", "home_item")
        .iter()
        .map(|r| (at(&r["item_i_d"]), at(&r["home_item_point_num"]) as i32))
        .collect();
    for r in rs {
        let id = at(&r[1]);
        if crate::housing::missing_model(id) {
            continue;
        }
        let fid = crate::housing::next_furniture(tx, i64::from(ch))
            .await
            .map_err(db_error)?;
        let item = pb::FurnitureDetailsInfo {
            furniture_id: fid,
            furniture_item_id: id,
            pos: Some(vec3(&r[2], true)?),
            rotation: Some(vec3(&r[3], true)?),
            layer_num: at(&r[4]),
        };
        sqlx::query("INSERT INTO of_native_home_furniture VALUES($1,$2,$3,$4,$5,$6)")
            .bind(i64::from(ch))
            .bind(fid)
            .bind(uid)
            .bind(i64::from(id))
            .bind(points.get(&id))
            .bind(item.encode_to_vec())
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
