use super::*;
use pb::PhotoSearchType as Tab;

pub(super) async fn list(
    tx: &mut Tx<'_>,
    uid: i64,
    q: pb::PhotoShareSearchReq,
    active: (u32, i64),
) -> Result<pb::PhotoShareSearchRsp> {
    let tab = Tab::try_from(q.search_type).map_err(|_| Fault::Code(3))?;
    let text = pb::PhotoSearchTextType::try_from(q.text_type).map_err(|_| Fault::Code(3))?;
    if q.end_index != 0 && q.end_index < q.start_index {
        return Err(Fault::Code(3));
    }
    let event = matches!(tab, Tab::Activity | Tab::ActivityRank);
    let mut terms = vec![];
    let mut pinned = vec![];
    if event {
        terms.push("p.activity=$2 AND p.cycle=$3");
    } else if tab == Tab::MyFavorite {
        terms.push("m.saved");
    } else if tab == Tab::MyShare {
        terms.push("p.owner=$1 AND NOT (p.code=ANY($5))");
        pinned=sqlx::query_scalar("SELECT code FROM of_native_photos WHERE owner=$1 AND activity<>0 ORDER BY posted DESC,code DESC LIMIT 2")
            .bind(uid).fetch_all(&mut **tx).await?;
    } else {
        terms.push("p.activity=0");
    }
    let mut number = 0;
    if matches!(tab, Tab::Search | Tab::SearchPage) {
        if matches!(
            text,
            pb::PhotoSearchTextType::Code | pb::PhotoSearchTextType::Uid
        ) {
            if q.text.len() > 19 || !q.text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Fault::Code(1674));
            }
            number = q.text.parse().map_err(|_| Fault::Code(1674))?;
            terms.push(if text == pb::PhotoSearchTextType::Code {
                "p.code=$6"
            } else {
                "p.owner=$6"
            });
        } else {
            if q.text.is_empty() || q.text.chars().count() > 60 || q.text.contains('\0') {
                return Err(Fault::Code(1674));
            }
            terms.push("(strpos(p.title,$7)>0 OR strpos(p.tag1,$7)>0 OR strpos(p.tag2,$7)>0 OR strpos(p.tag3,$7)>0 OR strpos(p.name,$7)>0)");
        }
    }
    if tab == Tab::Today {
        terms.push("p.posted>=$4");
    }
    let order = match tab {
        Tab::Today | Tab::Total => "p.likes DESC,",
        Tab::ActivityRank => "(p.likes+2*p.saves+5*p.downloads) DESC,",
        _ => "",
    };
    let cap = match tab {
        Tab::MyFavorite => 300,
        Tab::MyShare => i64::MAX,
        _ => 100,
    };
    let (maximum, remaining) = quota(tx, uid).await?;
    let total_args="WITH args AS (SELECT $1::bigint,$2::bigint,$3::bigint,$4::bigint,$5::bigint[],$6::bigint,$7::text)";
    let from=format!("FROM of_native_photos p LEFT JOIN of_native_photo_marks m ON m.code=p.code AND m.uid=$1 WHERE {}",terms.join(" AND "));
    let now = calendar::now();
    let day = (now - 18000).div_euclid(86400) * 86400 + 18000 - 28800;
    let count = format!("{total_args} SELECT count(*) FROM (SELECT 1 {from} LIMIT $8) capped");
    macro_rules! bind {
        ($q:expr) => {
            $q.bind(uid)
                .bind(if active.0 == 0 {
                    -1
                } else {
                    i64::from(active.0)
                })
                .bind(active.1)
                .bind(day * 1000)
                .bind(&pinned)
                .bind(number)
                .bind(&q.text)
        };
    }
    let regular: i64 = bind!(sqlx::query_scalar(&count))
        .bind(cap)
        .fetch_one(&mut **tx)
        .await?;
    let start = i64::from(q.start_index).min(regular);
    let mut req_end = if q.end_index == 0 {
        start + 8
    } else {
        i64::from(q.end_index)
    };
    let mut out = pb::PhotoShareSearchRsp {
        status: 1,
        total_num: (regular + pinned.len() as i64) as u32,
        upload_max_num: maximum,
        today_upload_limit: remaining,
        ..Default::default()
    };
    if q.start_index == 0 {
        for &id in pinned.iter().take(req_end as usize) {
            out.activity_photos
                .push(preview(detail(tx, uid, id, false).await?));
        }
        req_end -= out.activity_photos.len() as i64;
    }
    let end = req_end.clamp(start, start + 100).min(regular);
    let list=format!("{total_args} SELECT p.code,p.owner,p.activity,p.title,p.likes,p.name,coalesce(m.liked,false) liked,p.snapshot {from} ORDER BY {order}p.posted DESC,p.code DESC LIMIT $8 OFFSET $9");
    for r in bind!(sqlx::query(&list))
        .bind(end - start)
        .bind(start)
        .fetch_all(&mut **tx)
        .await?
    {
        let snap: Vec<u8> = r.get("snapshot");
        let snap = pb::PhotoDetailInfo::decode(snap.as_slice())?;
        let owner = r.get::<i64, _>("owner") as u32;
        let p = pb::PhotoPreviewInfo {
            code: r.get("code"),
            player_id: owner,
            player_label: owner,
            player_name: snap.player_name,
            head: snap.head,
            activity_id: r.get::<i64, _>("activity") as u32,
            title: r.get("title"),
            likes_total: r.get::<i64, _>("likes") as u32,
            likes_status: r.get("liked"),
            status: 1,
        };
        if event {
            out.activity_photos.push(p)
        } else {
            out.photos.push(p)
        }
    }
    out.end_index = end as u32;
    Ok(out)
}
fn preview(i: pb::PhotoDetailInfo) -> pb::PhotoPreviewInfo {
    pb::PhotoPreviewInfo {
        code: i.code,
        player_id: i.player_id,
        player_label: i.player_label,
        player_name: i.player_name,
        head: i.head,
        activity_id: i.activity_id,
        title: i.title,
        likes_total: i.likes_total,
        likes_status: i.likes_status,
        status: 1,
    }
}
