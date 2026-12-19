use super::*;
use sha2::{Digest, Sha256};
pub(super) struct Arcade {
    currency: u32,
    limits: [i64; 6],
    prizes: HashMap<u32, Vec<(u32, u32, i64)>>,
}
impl Arcade {
    pub(super) fn load(root: &Path, globals: &HashMap<&str, i32>) -> Result<Self> {
        let val = |s: &str| globals.get(s).copied().unwrap_or_default();
        let currency = u32::try_from(
            *globals
                .get("GameCredits_ItemId")
                .context("arcade credits")?,
        )?;
        let limits = [
            "GameCredits_DayMax",
            "GameCredits_WeekMax",
            "GameCredits_DayBonus",
            "GameCredits_WeekBonus",
            "GameCredits_DayMag",
            "GameCredits_WeekMag",
        ]
        .map(|k| i64::from(val(k)));
        let rules = config(root, "Reward")?;
        let index = |name: &str| -> Result<HashMap<u32, &serde_json::Value>> {
            Ok(rules[name]["datas"]
                .as_array()
                .context("arcade reward groups")?
                .iter()
                .map(|r| (id(r, "i_d"), r))
                .collect())
        };
        let world = index("world_level_pool")?;
        let pools = index("reward_pool")?;
        let items = index("reward_item_pool")?;
        let mut prizes = HashMap::new();
        for stars in 1..=3 {
            let key = 6000 + stars;
            let wp = world.get(&key).context("arcade world prize")?;
            let mut tiers = vec![];
            for w in wp["world_level_pool_group"]
                .as_array()
                .context("arcade world config")?
            {
                let group = pools.get(&id(w, "pool_i_d")).context("arcade pool")?;
                for g in group["reward_pool_group"]
                    .as_array()
                    .context("arcade groups")?
                {
                    for prize in items[&id(g, "reward_pool_group_i_d")]["reward_item_pool_group"]
                        .as_array()
                        .context("arcade prize list")?
                    {
                        anyhow::ensure!(
                            id(prize, "item_i_d") == currency
                                && id(prize, "item_min_count") == id(prize, "item_max_count"),
                            "arcade fixed prize"
                        );
                        tiers.push((
                            id(prize, "min_level_limit"),
                            prize
                                .get("max_level_limit")
                                .and_then(|v| v.as_u64())
                                .map_or(u32::MAX, |n| n as u32),
                            i64::from(id(prize, "item_min_count")),
                        ));
                    }
                }
            }
            prizes.insert(stars, tiers);
        }
        Ok(Self {
            currency,
            limits,
            prizes,
        })
    }
    async fn grant(
        &self,
        tx: &mut Tx<'_>,
        uid: i64,
        stars: u32,
        units: i64,
    ) -> Result<(Vec<pb::ItemDetail>, Vec<(u32, u32, Vec<u8>)>)> {
        let Some(tiers) = self.prizes.get(&stars) else {
            return Ok(Default::default());
        };
        let (day, week, remaining) = self.limits(tx, uid).await?;
        let level: i32 = sqlx::query_scalar("SELECT level FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
        let old = balance(tx, uid, self.currency).await?.0;
        let mut prize = tiers
            .iter()
            .filter(|(min, max, _)| (*min..=*max).contains(&(level as u32)))
            .map(|(_, _, n)| n)
            .sum::<i64>()
            * units;
        for (limit, left) in self.limits[..2].iter().zip(remaining) {
            if *limit > 0 {
                prize = prize.min(left)
            }
        }
        prize = prize.min(i64::from(u32::MAX) - old);
        if prize <= 0 {
            return Ok(Default::default());
        }
        let result = crate::economy::story_grant(tx, uid, &[(self.currency, prize)], false).await?;
        sqlx::query("INSERT INTO of_native_arcade_score SELECT $1,unnest($2::text[]),$3 ON CONFLICT(uid,period) DO UPDATE SET used=of_native_arcade_score.used+excluded.used").bind(uid).bind(vec![day,week]).bind(prize).execute(&mut **tx).await?;
        Ok(result)
    }
    async fn limits(&self, tx: &mut Tx<'_>, uid: i64) -> Result<(String, String, [i64; 6])> {
        let(day,week):(String,String)=sqlx::query_as("SELECT to_char(day,'YYYY-MM-DD'),to_char(date_trunc('week',day),'YYYY-MM-DD') FROM (SELECT transaction_timestamp() AT TIME ZONE 'Asia/Shanghai' - interval '5 hours' AS day)x").fetch_one(&mut **tx).await?;
        let (period_d, period_w) = (format!("d:{day}"), format!("w:{week}"));
        let keys = ["d", "w", "bd", "bw", "md", "mw"].map(|prefix| {
            format!(
                "{prefix}:{}",
                if prefix.ends_with('d') { &day } else { &week }
            )
        });
        let records: Vec<(String, i64)> = sqlx::query_as(
            "SELECT period,used FROM of_native_arcade_score WHERE uid=$1 AND period=ANY($2)",
        )
        .bind(uid)
        .bind(keys.as_slice())
        .fetch_all(&mut **tx)
        .await?;
        let records: HashMap<_, _> = records.into_iter().collect();
        Ok((
            period_d,
            period_w,
            std::array::from_fn(|i| {
                (self.limits[i] - records.get(&keys[i]).copied().unwrap_or(0)).max(0)
            }),
        ))
    }
}
static ARCADE: std::sync::OnceLock<Arc<Arcade>> = std::sync::OnceLock::new();
pub(super) fn install(root: &Path, globals: &HashMap<&str, i32>) -> Result<Arc<Arcade>> {
    if let Some(a) = ARCADE.get() {
        return Ok(a.clone());
    }
    let a = Arc::new(Arcade::load(root, globals)?);
    Ok(ARCADE.get_or_init(|| a).clone())
}
pub(crate) async fn award_arcade(
    tx: &mut Tx<'_>,
    uid: i64,
    stars: u32,
) -> Result<(Vec<pb::ItemDetail>, Vec<(u32, u32, Vec<u8>)>)> {
    ARCADE
        .get()
        .context("arcade reward catalog")?
        .grant(tx, uid, stars, 1)
        .await
}
fn solo(q: &pb::GomokuSinglePlayerRewardReq) -> Option<bool> {
    if q.board.len() != 169
        || !matches!(q.self_, 1 | 2)
        || !(0..13).contains(&q.last_row)
        || !(0..13).contains(&q.last_col)
    {
        return None;
    }
    let mut cells: [u8; 169] = [0; 169];
    let (mut first, mut second) = (0_i32, 0_i32);
    for (dst, &v) in cells.iter_mut().zip(&q.board) {
        match v {
            0 => {}
            1 => first += 1,
            2 => second += 1,
            _ => return None,
        }
        *dst = v as u8;
    }
    let last = (q.last_row * 13 + q.last_col) as usize;
    if !(0..=1).contains(&(first - second)) || cells[last] != q.self_ as u8 {
        return None;
    }
    let final_stone = if first > second { 1 } else { 2 };
    let wins = |b: &[u8]| {
        (0..169)
            .filter(|&i| crate::scene::gomoku::line(b, i / 13, i % 13))
            .collect::<Vec<_>>()
    };
    let winning = wins(&cells);
    if winning.is_empty() {
        return (!cells.contains(&0)).then_some(false);
    }
    if winning.iter().any(|&i| cells[i] != final_stone) {
        return None;
    }
    let won = final_stone == q.self_ as u8;
    for cell in if won { vec![last] } else { winning } {
        cells[cell] = 0;
        if wins(&cells).is_empty() {
            return Some(won);
        }
        cells[cell] = final_stone;
    }
    None
}
async fn balance(tx: &mut Tx<'_>, uid: i64, item: u32) -> Result<(i64, Option<pb::ItemDetail>)> {
    let raw:Option<Vec<u8>>=sqlx::query_scalar("SELECT payload FROM of_native_econ_inventory WHERE uid=$1 AND item_key=$2 AND NOT instance").bind(uid).bind(i64::from(item)).fetch_optional(&mut **tx).await?;
    let data = raw.as_deref().map(pb::ItemDetail::decode).transpose()?;
    let count = match data
        .as_ref()
        .and_then(|d| d.main_item.as_ref())
        .and_then(|m| m.item.as_ref())
    {
        Some(pb::item_info::Item::BaseItem(b)) => b.num,
        _ => 0,
    };
    Ok((count, data))
}
impl Housing {
    pub(super) async fn arcade(
        &self,
        db: &PgPool,
        p: &Peer,
        key: Key,
        packet: &Packet,
    ) -> Result<()> {
        let uid = i64::from(p.player.uid);
        let mut tx = db.begin().await?;
        if packet.msg_id == 2515 {
            pb::MpPlayRoomRewardInfoReq::decode(packet.body.clone())?;
            let (_, _, limits) = self.arcade.limits(&mut tx, uid).await?;
            let [d, w, bd, bw, md, mw] = limits.map(|n| n as u32);
            tx.commit().await?;
            return send(
                p,
                2516,
                packet.packet_id,
                pb::MpPlayRoomRewardInfoRsp {
                    status: 1,
                    score_day_remain: d,
                    score_week_remain: w,
                    extra_bonus_day_remain: bd,
                    extra_bonus_week_remain: bw,
                    extra_mag_day_remain: md,
                    extra_mag_week_remain: mw,
                },
            );
        }
        let q = pb::GomokuSinglePlayerRewardReq::decode(packet.body.clone())?;
        let failed = |code| {
            send(
                p,
                4601,
                packet.packet_id,
                pb::GomokuSinglePlayerRewardRsp {
                    status: code,
                    ..Default::default()
                },
            )
        };
        if key.0 != PLAZA {
            return failed(3);
        }
        let Some(won) = solo(&q) else {
            return failed(3);
        };
        let mut rsp = pb::GomokuSinglePlayerRewardRsp {
            status: 1,
            is_self_win: won,
            ..Default::default()
        };
        if !q.is_use_game_coin {
            return send(p, 4601, packet.packet_id, rsp);
        }
        Self::actor(&mut tx, p).await?;
        let mut digest = Sha256::new();
        digest.update(q.board.iter().map(|&n| n as u8).collect::<Vec<_>>());
        digest.update([q.self_ as u8, q.last_row as u8, q.last_col as u8]);
        let hash = digest.finalize();
        let saved: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT receipt FROM of_native_gomoku_solo WHERE uid=$1 AND digest=$2",
        )
        .bind(uid)
        .bind(&hash[..])
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(raw) = saved {
            return Ok(p.send(4601, packet.packet_id, raw.into())?);
        }
        let (tokens, ticket) = balance(&mut tx, uid, 117).await?;
        let count = tokens.clamp(0, 3);
        if count == 0 {
            return failed(13);
        }
        let (deltas, frames) = self
            .arcade
            .grant(&mut tx, uid, if won { 3 } else { 2 }, count)
            .await?;
        if deltas.is_empty() {
            return send(p, 4601, packet.packet_id, rsp);
        }
        let mut ticket = ticket.context("arcade token")?;
        if let Some(pb::item_info::Item::BaseItem(b)) =
            ticket.main_item.as_mut().and_then(|m| m.item.as_mut())
        {
            b.num -= count
        }
        sqlx::query("INSERT INTO of_native_econ_items VALUES($1,false,117,$2) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload").bind(uid).bind(ticket.encode_to_vec()).execute(&mut *tx).await?;
        rsp.items = deltas;
        sqlx::query("INSERT INTO of_native_gomoku_solo VALUES($1,$2,$3) ON CONFLICT(uid) DO UPDATE SET digest=excluded.digest,receipt=excluded.receipt").bind(uid).bind(&hash[..]).bind(rsp.encode_to_vec()).execute(&mut *tx).await?;
        tx.commit().await?;
        for (id, pid, raw) in frames {
            if id == 1400 {
                let mut pack = pb::PackNotice::decode(raw.as_slice())?;
                pack.items.push(ticket.clone());
                send(p, id, pid, pack)?
            } else {
                p.send(id, pid, raw.into())?
            }
        }
        send(p, 4601, packet.packet_id, rsp)
    }
}
