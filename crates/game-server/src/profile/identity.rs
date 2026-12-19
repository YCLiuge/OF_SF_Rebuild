use super::*;
use icu_properties::{
    props::{GeneralCategory, GeneralCategoryGroup as Group},
    CodePointMapData,
};
pub(crate) fn visible(input: &str) -> bool {
    let category = CodePointMapData::<GeneralCategory>::new();
    let mut visible = false;
    for c in input.chars() {
        let k = category.get(c);
        if c != ' ' && (Group::Other.contains(k) || Group::Separator.contains(k)) {
            return false;
        }
        visible |= !Group::Mark.contains(k)
            && c != ' '
            && !matches!(
                c,
                '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
            );
    }
    visible
}
fn birthday(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some(String::new());
    }
    let mut parts = value.split('-');
    let [y, m, d] = [parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some()
        || y.len() != 4
        || !(1..=2).contains(&m.len())
        || !(1..=2).contains(&d.len())
        || ![y, m, d]
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let (y, m, d) = (
        y.parse::<u32>().ok()?,
        m.parse::<u32>().ok()?,
        d.parse::<u32>().ok()?,
    );
    let end = match m {
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    };
    (y > 0 && (1..=end).contains(&d)).then(|| format!("{y:04}-{m:02}-{d:02}"))
}
pub(super) async fn rename(db: &PgPool, scene: &Scene, p: &Peer, req: &Packet) -> io::Result<()> {
    let r = pb::ChangeNickNameReq::decode(req.body.clone()).map_err(io::Error::other)?;
    let name: String = r.nick_name.trim().nfc().collect();
    let mut result = pb::ChangeNickNameRsp {
        status: 3,
        ..Default::default()
    };
    if let (true, Ok(key), Some(day)) = (
        visible(&r.nick_name),
        crate::accounts::name_key(&name),
        birthday(&r.birthday),
    ) {
        match sqlx::query_scalar::<_,bool>("UPDATE of_native_players SET name=$2,name_key=$3,birthday=coalesce(nullif($4,''),birthday) WHERE uid=$1 AND epoch=$5 RETURNING NOT hide_birthday AND right(birthday,5)=to_char(CURRENT_DATE,'MM-DD')")
            .bind(i64::from(p.player.uid)).bind(&name).bind(key).bind(day).bind(p.player.epoch).fetch_optional(db).await {
            Ok(Some(birthday))=>{scene.rename(p,&name,birthday);result.nick_name=name;result.status=1}
            Ok(None)=>return Err(io::ErrorKind::NotConnected.into()),
            Err(sqlx::Error::Database(e)) if e.is_unique_violation()=>result.status=pb::StatusCode::DuplicatedName as i32,
            Err(e)=>return Err(io::Error::other(e)),
        }
    }
    send(p, 1512, req.packet_id, result)
}
