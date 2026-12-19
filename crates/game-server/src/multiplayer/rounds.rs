use super::{
    beacon::{self, Effects},
    *,
};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
pub(super) mod play;
pub(super) fn millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub(super) struct Level {
    entities: i32,
    duration: i64,
    prizes: Vec<i32>,
}
pub(super) struct Courses {
    levels: HashMap<u32, Level>,
    selections: HashMap<u32, Vec<u32>>,
    countdown: i64,
    timeout: i64,
    cooldown: i64,
    hide: i64,
    pub(super) running: Mutex<BTreeSet<i64>>,
}
impl Courses {
    pub fn load(
        root: &Path,
        team: &serde_json::Value,
        rule: impl Fn(&str) -> Result<i64>,
    ) -> Result<Self> {
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("data/ScenesConfigAsset.json"))?)?;
        let rows = &config["MiniGameInfos"];
        let mut levels = HashMap::new();
        for r in rows
            .as_array()
            .or_else(|| rows["datas"].as_array())
            .context("MiniGameInfos")?
        {
            levels.insert(
                r["ID"].as_u64().context("course id")? as u32,
                Level {
                    entities: r["EntityCount"].as_i64().unwrap_or(0) as i32,
                    duration: 1000 * r["Duration"].as_i64().unwrap_or(0),
                    prizes: r["RewardParams"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| p.as_i64().map(|p| p as i32))
                        .collect(),
                },
            );
        }
        let selections = team["sub_mode"]["datas"]
            .as_array()
            .context("team sub modes")?
            .iter()
            .map(|s| {
                let choices = s["sub_mode_items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m["index"].as_u64().map(|n| n as u32))
                    .filter(|n| levels.contains_key(n))
                    .collect();
                (s["i_d"].as_u64().unwrap_or(0) as u32, choices)
            })
            .collect();
        Ok(Self {
            levels,
            selections,
            countdown: 1000 * rule("TeamPlayStartCountDown")?,
            timeout: 1000 * rule("TeamPlayForceStartWaitTime")?,
            cooldown: 1000 * rule("TeamGameRestrictJoin")?,
            hide: 1000 * rule("TeamPlayPlatformHideWaitTime")?,
            running: Default::default(),
        })
    }
}
#[derive(Serialize, Deserialize, Default)]
pub(super) struct Round {
    mode: i32,
    level: u32,
    players: Vec<u32>,
    pub active: Vec<u32>,
    ready: BTreeSet<u32>,
    pub start: i64,
    pub(super) opened: i64,
    closed: i64,
    objects: BTreeMap<i32, u32>,
    visible: BTreeSet<i32>,
    contacts: BTreeMap<u32, BTreeSet<i32>>,
    hides: BTreeMap<i32, i64>,
    finish: BTreeMap<u32, i64>,
}
pub(super) async fn get(tx: &mut Tx<'_>, id: i64) -> Result<Option<Round>> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT state FROM of_native_mp_rounds WHERE team=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}
pub(super) async fn exists(tx: &mut Tx<'_>, id: i64) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_mp_rounds WHERE team=$1)")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?,
    )
}
impl Round {
    pub fn info(&self, pid: u32, c: &Courses) -> pb::MpPlayRoomInfo {
        let entities = c.levels[&self.level].entities;
        pb::MpPlayRoomInfo {
            is_ready: self.ready.contains(&pid),
            game_start_time: self.start,
            destroy_object: (self.mode == 1).then(|| pb::MpPlayRoomInfoDestroyObject {
                remain_object_list: (1..=entities)
                    .filter(|id| !self.objects.contains_key(id))
                    .collect(),
            }),
            magic_platform: (self.mode == 2).then(|| pb::MpPlayRoomInfoMagicPlatform {
                show_platform_list: self.visible.iter().copied().collect(),
                finished_player_list: self.finish.keys().copied().collect(),
            }),
            ..Default::default()
        }
    }
    fn event(&self, e: &mut Effects, v: Vec<pb::MpPlayRoomEvent>) {
        if !v.is_empty() {
            e.push((
                self.active.clone(),
                2504,
                bytes(pb::MpPlayRoomEventNotice {
                    status: 1,
                    events: v,
                }),
            ))
        }
    }
    fn signal(&self, e: &mut Effects, kind: i32, time: i64) {
        self.event(
            e,
            vec![pb::MpPlayRoomEvent {
                event_type: kind,
                time,
                game_start_time: self.start,
                play_mode: self.mode,
                ..Default::default()
            }],
        );
    }
    async fn save(&self, tx: &mut Tx<'_>, id: i64, c: &Courses) -> Result<()> {
        let end = if self.closed > 0 {
            self.closed + c.cooldown
        } else if self.start == 0 {
            self.opened + c.timeout
        } else {
            self.start + c.levels[&self.level].duration
        };
        let due = self
            .hides
            .values()
            .copied()
            .filter(|_| self.closed == 0)
            .min()
            .unwrap_or(end)
            .min(end);
        sqlx::query("INSERT INTO of_native_mp_rounds VALUES($1,$2,$3) ON CONFLICT(team) DO UPDATE SET due=excluded.due,state=excluded.state").bind(id).bind(due).bind(serde_json::to_string(self)?).execute(&mut **tx).await?;
        Ok(())
    }
    fn platforms(&mut self, c: &Courses, e: &mut Effects, now: i64) {
        let max = c.levels[&self.level].entities;
        let mut shown: BTreeSet<i32> = [1].into();
        for pads in self.contacts.values() {
            for p in pads {
                shown.extend((p - 1..=p + 1).filter(|x| (1..=max).contains(x)));
            }
        }
        for p in &shown {
            let cancelled = self.hides.remove(p).is_some();
            if self.visible.insert(*p) || cancelled {
                self.event(
                    e,
                    vec![pb::MpPlayRoomEvent {
                        event_type: 9,
                        id: *p,
                        time: now,
                        ..Default::default()
                    }],
                );
            }
        }
        for p in self.visible.difference(&shown).copied().collect::<Vec<_>>() {
            if self
                .hides
                .insert(p, *self.hides.get(&p).unwrap_or(&(now + c.hide)))
                .is_none()
            {
                self.event(
                    e,
                    vec![pb::MpPlayRoomEvent {
                        event_type: 11,
                        id: p,
                        time: now,
                        ..Default::default()
                    }],
                );
            }
        }
    }
}
impl Teams {
    pub(super) async fn start_round(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        t: &Team,
        e: &mut Effects,
    ) -> Result<Bytes> {
        if i64::from(p.player.uid) != t.2 {
            return Ok(failure(1609));
        }
        if exists(tx, t.0).await? {
            return Ok(failure(1647));
        }
        let Some(mut b) = beacon::get(tx, t.0).await? else {
            return Ok(failure(1623));
        };
        let mode = self.mode(t.3 as u32, t.4 as u32).context("team mode")?;
        if b.members.len() < mode.min as usize {
            return Ok(failure(1644));
        }
        if !b.can_start {
            return Ok(failure(1645));
        }
        let mut actors: Vec<Peer> = Vec::with_capacity(b.members.len());
        for uid in b.members.keys() {
            let Some(peer) = s
                .online_peer(*uid)
                .filter(|peer| beacon::nearby(s, peer, &b, self.range))
            else {
                return Ok(failure(1625));
            };
            actors.push(peer)
        }
        let collapse = rules::active().enable_collapse_rooms != 0
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM of_native_mp_collapse WHERE team=$1)",
            )
            .bind(t.0)
            .fetch_one(&mut **tx)
            .await?;
        let sub = if collapse { 100601 } else { mode.sub };
        let play = if collapse { 5 } else { mode.play };
        let Some(level) = self
            .courses
            .selections
            .get(&sub)
            .and_then(|ids| ids.choose(&mut rand::thread_rng()))
            .copied()
        else {
            return Ok(failure(12));
        };
        let pack =
            match crate::economy::payments::pay(tx, t.2, &[(mode.currency, mode.cost)].into())
                .await?
            {
                Ok(pack) => pack,
                Err(code) => return Ok(failure(code)),
            };
        let players: Vec<_> = actors.iter().map(|p| p.player.uid).collect();
        let r = Round {
            mode: play,
            level,
            players: players.clone(),
            active: players,
            opened: millis(),
            visible: [1].into(),
            ..Default::default()
        };
        r.save(tx, t.0, &self.courses).await?;
        if collapse {
            sqlx::query("DELETE FROM of_native_mp_collapse WHERE team=$1")
                .bind(t.0)
                .execute(&mut **tx)
                .await?;
        }
        b.mode_info = Some(pb::MpGameModeInfo {
            mode_id: t.3 as u32,
            sub_mode_id: sub,
            game_mode: play,
            gameplay_id: level,
        });
        b.status = 4;
        if mode.cost > 0 {
            e.push((vec![p.player.uid], 1400, bytes(pack)));
        }
        self.relay(tx, t, &mut b, e, false, vec![]).await?;
        for peer in actors {
            e.push((
                vec![peer.player.uid],
                2468,
                bytes(pb::MpRoomEnterNotice {
                    status: 1,
                    room_info: Some(r.info(peer.player.uid, &self.courses)),
                    game_mode_info: b.mode_info,
                }),
            ));
            e.round_seat(peer.player.uid,t.0 as u32);
        }
        e.push((
            vec![p.player.uid],
            2465,
            bytes(pb::MpRoomAssignHostNotice {
                status: 1,
                room_id: t.0 as u32,
            }),
        ));
        Ok(bytes(pb::MpGameStartRsp {
            status: 1,
            team_id: t.0 as u32,
        }))
    }
    pub(super) async fn close_round(
        &self,
        tx: &mut Tx<'_>,
        t: &Team,
        e: &mut Effects,
    ) -> Result<()> {
        if let Some(r) = get(tx, t.0).await? {
            for uid in &r.active {e.round_seat(*uid,0);}
            e.push((
                r.active,
                2467,
                bytes(pb::MpRoomDismissNotice {
                    status: 1,
                    team_id: t.0 as u32,
                }),
            ))
        }
        sqlx::query("DELETE FROM of_native_mp_rounds WHERE team=$1")
            .bind(t.0)
            .execute(&mut **tx)
            .await?;
        if let Some(mut b) = beacon::get(tx, t.0).await? {
            let prior = b.members.keys().copied().collect();
            b.status = 1;
            b.members.clear();
            self.relay(tx, t, &mut b, e, false, prior).await?;
        }
        Ok(())
    }
    pub(super) async fn withdraw(
        &self,
        tx: &mut Tx<'_>,
        t: &Team,
        r: &mut Round,
        uid: u32,
        e: &mut Effects,
    ) -> Result<()> {
        e.round_seat(uid,0);
        r.active.retain(|u| *u != uid);
        r.ready.remove(&uid);
        r.contacts.remove(&uid);
        e.push((
            r.active.clone(),
            2519,
            bytes(pb::MpPlayRoomExitNotice {
                status: 1,
                team_id: t.0 as u32,
                player_id: uid,
            }),
        ));
        if !r.active.is_empty() && r.start != 0 && r.closed == 0 {
            if r.mode == 2 {
                r.platforms(&self.courses, e, millis())
            }
            if r.mode == 5 && r.active.iter().all(|u| r.finish.contains_key(u)) {
                return self.settle(tx, t, r, e, millis()).await;
            }
        }
        r.save(tx, t.0, &self.courses).await?;
        if r.active.is_empty() || r.start == 0 {
            self.close_round(tx, t, e).await?;
        }
        Ok(())
    }
    async fn settle(
        &self,
        tx: &mut Tx<'_>,
        t: &Team,
        r: &mut Round,
        e: &mut Effects,
        now: i64,
    ) -> Result<()> {
        if r.closed > 0 {
            return Ok(());
        }
        r.closed = now;
        let data = &self.courses.levels[&r.level];
        let mut rank = pb::MpPlayRoomRankInfo::default();
        let points = match r.mode {
            1 => {
                let mut counts = HashMap::new();
                for uid in r.objects.values() {
                    *counts.entry(*uid).or_default() += 1
                }
                rank.destroy_object = r
                    .players
                    .iter()
                    .map(|u| pb::MpPlayRoomRankDestroyObject {
                        player_id: *u,
                        count: *counts.get(u).unwrap_or(&0),
                    })
                    .collect();
                rank.destroy_object
                    .sort_by_key(|p| (std::cmp::Reverse(p.count), p.player_id));
                r.objects.len() as i32
            }
            2 => {
                rank.magic_platform = r
                    .finish
                    .iter()
                    .map(|(&p, &time)| pb::MpPlayRoomRankMagicPlatform { player_id: p, time })
                    .collect();
                rank.magic_platform.sort_by_key(|p| (p.time, p.player_id));
                (r.finish.len() * 100 / r.players.len()) as i32
            }
            _ => {
                rank.collapse_object = r
                    .players
                    .iter()
                    .map(|u| pb::MpPlayRoomRankCollapseObject {
                        player_id: *u,
                        count: u32::from(!r.finish.contains_key(u) && r.active.contains(u)),
                    })
                    .collect();
                rank.collapse_object
                    .sort_by_key(|p| (std::cmp::Reverse(p.count), p.player_id));
                0
            }
        };
        rank.star = data.prizes.iter().filter(|n| points >= **n).count() as i32;
        r.event(
            e,
            vec![pb::MpPlayRoomEvent {
                event_type: 3,
                time: now,
                play_mode: r.mode,
                star: rank.star,
                game_start_time: r.start,
                ..Default::default()
            }],
        );
        // The actor locks are acquired in UID order by both event and timer transactions.
        for uid in &r.active {
            let (rewards, frames) =
                crate::housing::award_arcade(tx, i64::from(*uid), rank.star as u32).await?;
            for (id, _, raw) in frames {
                e.push((vec![*uid], id, Bytes::from(raw)));
            }
            e.push((
                vec![*uid],
                2514,
                bytes(pb::MpPlayRoomSettlementNotice {
                    status: 1,
                    gameplay_id: r.level,
                    play_mode: r.mode,
                    total_consume_time: (now - r.start).clamp(0, data.duration),
                    rank: Some(rank.clone()),
                    rewards,
                    ..Default::default()
                }),
            ));
        }
        r.save(tx, t.0, &self.courses).await
    }
}
