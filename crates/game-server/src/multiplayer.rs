//! PostgreSQL owns team membership. A per-team async gate preserves commit and notification order.
use crate::{management::rules, network::Peer, proto as pb, scene::Scene, wire::Packet};
use anyhow::{Context, Result};
use prost::{bytes::Bytes, Message};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use unicode_normalization::UnicodeNormalization;
mod beacon;
mod readiness;
pub(crate) mod import;
mod roster;
mod rounds;
type Tx<'a> = Transaction<'a, Postgres>;
type Team = (i64, String, i64, i64, i64);
type Notice = (Vec<u32>, u32, Bytes);
pub(crate) struct RoundLogin {
    team: i64,
    gate: OwnedMutexGuard<()>,
}
struct Mode {
    sub: u32,
    max: u32,
    min: u32,
    currency: u32,
    cost: i64,
    play: i32,
}
pub struct Teams {
    courses: rounds::Courses,
    modes: HashMap<u32, Vec<Mode>>,
    name_max: usize,
    cooldown: i64,
    range: i64,
    beacon_roles: Mutex<HashMap<u32, Arc<pb::MpBeacon>>>,
    gates: Mutex<HashMap<i64, Weak<AsyncMutex<()>>>>,
}
static LIVE: OnceLock<Teams> = OnceLock::new();
pub fn service() -> Result<&'static Teams> {
    LIVE.get().context("team service unavailable")
}
pub fn load(path: &Path) -> Result<()> {
    if LIVE.get().is_some() {
        return Ok(());
    }
    let read = |f: &str| -> Result<serde_json::Value> {
        Ok(serde_json::from_slice(&std::fs::read(
            path.join("data").join(format!("{f}.json")),
        )?)?)
    };
    let num = |r: &serde_json::Value, k: &str| r[k].as_u64().unwrap_or(0) as u32;
    let table = read("TeamGameplay")?;
    let mut modes = HashMap::new();
    for r in table["mode"]["datas"]
        .as_array()
        .context("team mode rows")?
    {
        modes.insert(
            num(r, "i_d"),
            r["mode_items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|m| Mode {
                    sub: num(m, "sub_mode_id"),
                    max: num(m, "player_max"),
                    min: num(m, "player_min"),
                    currency: m["room_cost"][0].as_u64().unwrap_or_default() as u32,
                    cost: m["room_cost"][1].as_i64().unwrap_or_default(),
                    play: num(m, "new_play_mode") as i32,
                })
                .collect(),
        );
    }
    let conf = read("GlobalConfig")?;
    let value = |k: &str| -> Result<i64> {
        Ok(conf["config"]["datas"]
            .as_array()
            .context("team rules")?
            .iter()
            .find(|r| r["key"] == k)
            .and_then(|r| r["values"][0].as_str())
            .with_context(|| format!("missing {k}"))?
            .parse()?)
    };
    let _ = LIVE.set(Teams {
        courses: rounds::Courses::load(path, &table, value)?,
        modes,
        name_max: usize::try_from(value("TeamNameMaxLen")?)?,
        cooldown: value("TeamKickRejoinCD")?,
        range: value("BeaconRange")?,
        beacon_roles: Default::default(),
        gates: Default::default(),
    });
    Ok(())
}
fn bytes(m: impl Message) -> Bytes {
    m.encode_to_vec().into()
}
fn failure(code: i32) -> Bytes {
    bytes(pb::MpTeamDismissRsp { status: code })
}
fn publish(scene: &Scene, notices: impl IntoIterator<Item = Notice>) {
    for (players, id, b) in notices {
        for uid in players {
            if let Some(peer) = scene.online_peer(uid) {
                let _ = peer.send(id, 0, b.clone());
            }
        }
    }
}
impl Teams {
    async fn gate(&self, id: i64) -> OwnedMutexGuard<()> {
        let gate = {
            let mut gs = self.gates.lock().unwrap();
            if let Some(v) = gs.get(&id).and_then(Weak::upgrade) {
                v
            } else {
                if gs.len() > 128 {
                    gs.retain(|_, w| w.strong_count() > 0)
                }
                let v = Arc::new(AsyncMutex::new(()));
                gs.insert(id, Arc::downgrade(&v));
                v
            }
        };
        gate.lock_owned().await
    }
    pub(crate) async fn member_gate(&self,db:&PgPool,uid:i64)->Result<Option<OwnedMutexGuard<()>>>{
        let team=sqlx::query_scalar::<_,i64>("SELECT team FROM of_native_mp_members WHERE player=$1").bind(uid).fetch_optional(db).await?;
        if let Some(t)=team{Ok(Some(self.gate(t).await))}else{Ok(None)}
    }
    pub(crate) async fn visit(&self,tx:&mut Tx<'_>,p:&Peer)->Result<Option<i64>>{
        let team=p.room_team();if team==0{return Ok(None)}
        Ok(rounds::get(tx,i64::from(team)).await?.filter(|r|r.active.contains(&p.player.uid)).map(|r|r.opened))
    }
    fn mode(&self, id: u32, sub: u32) -> Option<&Mode> {
        let v = self.modes.get(&id)?;
        if sub == 0 {
            v.first()
        } else {
            v.iter().find(|m| m.sub == sub)
        }
    }
    fn name(&self, text: &str, default: Option<&str>) -> Result<String, i32> {
        let max = self
            .name_max
            .min(rules::active().mp_team_name_length as usize);
        let mut value = text.trim().nfc().collect::<String>();
        if value.is_empty() {
            if let Some(default) = default {
                value = format!("{default}的队伍").chars().take(max).collect();
            }
        }
        if value.is_empty() {
            return Err(1602);
        }
        if value.chars().count() > max {
            return Err(1603);
        }
        let cats =
            icu_properties::CodePointMapData::<icu_properties::props::GeneralCategory>::new();
        if value
            .chars()
            .all(|c| cats.get(c) == icu_properties::props::GeneralCategory::DecimalNumber)
        {
            return Err(1604);
        }
        if value
            .chars()
            .any(|c| matches!(c, '<' | '>') || invalid_char(c))
        {
            return Err(1605);
        }
        Ok(value)
    }
    async fn team(&self, tx: &mut Tx<'_>, id: i64) -> Result<Option<Team>> {
        Ok(sqlx::query_as(
            "SELECT id,name,leader,mode,sub FROM of_native_mp_teams WHERE id=$1 FOR NO KEY UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
    }
    // A reconnect must have its audience before the first 1016 and ENTER.
    // The beacon cache only selects candidates. Check the authenticated
    // session, membership and live round together under the team's gate.
    pub(crate) async fn resume_before_entry(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
    ) -> Result<Option<RoundLogin>> {
        if p.plaza_on_login.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(None);
        }
        let candidate = self
            .beacon_roles
            .lock()
            .unwrap()
            .get(&p.player.uid)
            .filter(|b| b.status == 4)
            .map(|b| b.owner_id);
        let Some(id) = candidate else { return Ok(None) };
        let team = i64::from(id);
        let gate = self.gate(team).await;
        let saved: Option<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT r.state,b.data FROM of_native_mp_members m
             JOIN of_native_mp_rounds r ON r.team=m.team
             JOIN of_native_mp_beacons b ON b.team=m.team
             JOIN of_native_players p ON p.uid=m.player
             WHERE m.player=$1 AND p.epoch=$2 AND m.team=$3",
        )
        .bind(i64::from(p.player.uid))
        .bind(p.player.epoch)
        .bind(team)
        .fetch_optional(db)
        .await?;
        let Some((state, raw)) = saved else { return Ok(None) };
        let round: rounds::Round = serde_json::from_str(&state)?;
        let beacon = pb::MpBeacon::decode(raw.as_slice())?;
        if !round.active.contains(&p.player.uid)
            || (p.player.scene, p.player.channel) != (beacon.scene_id, beacon.channel_label)
        {
            return Ok(None);
        }
        s.set_round_room(p, id);
        anyhow::ensure!(p.room_team() == id, "round login closed before entry");
        Ok(Some(RoundLogin { team, gate }))
    }
    pub(crate) async fn login(
        &self,
        db: &PgPool,
        s: &Scene,
        p: &Peer,
        resume: Option<RoundLogin>,
    ) -> Result<()> {
        let uid = i64::from(p.player.uid);
        let reset_plaza=p.plaza_on_login.swap(false,std::sync::atomic::Ordering::AcqRel);
        let own: Option<i64> = if let Some(login) = &resume {
            Some(login.team)
        } else {
            sqlx::query_scalar("SELECT team FROM of_native_mp_members WHERE player=$1")
                .bind(uid)
                .fetch_optional(db)
                .await?
        };
        if let Some(id) = own {
            // Keep dismissal ordered after 2462, without reacquiring our gate.
            let _gate = match resume {
                Some(login) => login.gate,
                None => self.gate(id).await,
            };
            let mut tx = db.begin().await?;
            if let Some(team) = self.team(&mut tx, id).await? {
                let mut detail = self.detail(&mut tx, s, &team).await?;
                if detail
                    .members
                    .as_ref()
                    .is_some_and(|m| m.members.contains_key(&p.player.uid))
                {
                    let beacon = beacon::get(&mut tx, id).await?;
                    let mut room = None;
                    let mut out = beacon::Effects::default();
                    if let Some(mut round) = rounds::get(&mut tx, id).await? {
                        if round.active.contains(&p.player.uid) {
                            if !reset_plaza && beacon.as_ref().is_some_and(|b| {
                                s.location(p) == Some((b.scene_id, b.channel_label))
                            }) && s.dungeon(p).is_none()
                            {
                                out.round_seat(p.player.uid,id as u32);
                                room = Some(round.info(p.player.uid, &self.courses));
                                if let Some(base) = &mut detail.base {
                                    base.mode_info = beacon.as_ref().and_then(|b| b.mode_info);
                                }
                            } else {
                                rounds::play::lock_players(&mut tx, id).await?;
                                self.withdraw(&mut tx, &team, &mut round, p.player.uid, &mut out)
                                    .await?;
                            }
                        }
                    }
                    let beacon = if room.is_none() {
                        beacon::get(&mut tx, id).await?
                    } else {
                        beacon
                    };
                    tx.commit().await?;
                    out.commit(self, s);
                    p.send(
                        2462,
                        0,
                        bytes(pb::PlayerMpGameNotice {
                            status: 1,
                            m_p_team: Some(detail),
                            beacon: beacon.map(|b| crate::scene::beacon_view(b, team.2 as u32, p.player.uid)),
                            m_p_room: room,
                        }),
                    )?;
                }
            }
        }
        Ok(())
    }
    pub async fn handle(&self, db: &PgPool, s: &Scene, p: &Peer, q: &Packet) -> Result<()> {
        let ready = match readiness::Request::decode(q) {
            Ok(request) => request,
            Err(reply) => return Ok(p.send(q.msg_id + 1, q.packet_id, reply)?),
        };
        let uid = i64::from(p.player.uid);
        let known = ready.as_ref().and_then(|_| self.beacon_team(p.player.uid));
        let team_id = if let Some(id) = known {
            id
        } else if q.msg_id == 2445 {
            let wanted = i64::from(pb::MpTeamJoinReq::decode(q.body.clone())?.team_id);
            // The native wire key is the team. Only resolve an older captain
            // alias when that number does not name a live team.
            sqlx::query_scalar::<_, i64>(
                "SELECT team FROM of_native_mp_beacons WHERE owner=$1
                 AND NOT EXISTS(SELECT FROM of_native_mp_teams WHERE id=$1)",
            )
            .bind(wanted)
            .fetch_optional(db)
            .await?
            .unwrap_or(wanted)
        } else {
            sqlx::query_scalar("SELECT team FROM of_native_mp_members WHERE player=$1")
                .bind(uid)
                .fetch_optional(db)
                .await?
                .unwrap_or(-uid)
        };
        let _gate = self.gate(team_id).await;
        if let Some(request) = &ready {
            if let Some(status) = self.retry_status(s, p, team_id, request) {
                return Ok(p.send(q.msg_id + 1, q.packet_id, request.reply(status))?);
            }
        }
        let mut tx = db.begin().await?;
        if matches!(q.msg_id, 2501 | 2517 | 4700) {
            rounds::play::lock_players(&mut tx, team_id).await?;
        }
        sqlx::query("SELECT FROM of_native_players WHERE uid=$1 AND epoch=$2 FOR NO KEY UPDATE")
            .bind(uid)
            .bind(p.player.epoch)
            .fetch_one(&mut *tx)
            .await?;
        let own: Option<i64> =
            sqlx::query_scalar("SELECT team FROM of_native_mp_members WHERE player=$1")
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await?;
        let mut notices = beacon::Effects::default();
        let reply = if let Some(ready) = ready {
            let status = if own != Some(team_id) || !ready.matches(team_id) {
                pb::StatusCode::MpNotInTeam
            } else if let Some(team) = self.team(&mut tx, team_id).await? {
                self.ready(&mut tx, s, p, &team, ready.in_place, &mut notices).await?
            } else {
                pb::StatusCode::MpNotInTeam
            };
            ready.reply(status)
        } else if q.msg_id == 2406 {
            self.create(
                &mut tx,
                s,
                p,
                pb::MpTeamCreateReq::decode(q.body.clone())?,
                own,
            )
            .await?
        } else if q.msg_id == 2445 {
            self.join(
                &mut tx,
                s,
                p,
                pb::MpTeamJoinReq {
                    team_id: team_id as u32,
                    ..pb::MpTeamJoinReq::decode(q.body.clone())?
                },
                own,
                &mut notices,
            )
            .await?
        } else if own != Some(team_id) {
            if q.msg_id == 2414
                && matches!(pb::MpBeaconActionReq::decode(q.body.clone())?.action, 1..=3)
            {
                notices.late.push((2424, beacon::local_clear(p)));
            }
            failure(match q.msg_id {
                2443 => 1618,
                4700 if rules::active().enable_collapse_rooms == 0 => 30,
                2501 | 2505 | 2517 | 4700 => 1628,
                _ => 1608,
            })
        } else if let Some(team) = self.team(&mut tx, team_id).await? {
            self.modify(&mut tx, s, p, q, team, &mut notices).await?
        } else {
            failure(1608)
        };
        tx.commit().await?;
        let late = notices.commit(self, s);
        p.send(q.msg_id + 1, q.packet_id, reply)?;
        for (id, b) in late {
            p.send(id, 0, b)?
        }
        Ok(())
    }
    async fn create(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        r: pb::MpTeamCreateReq,
        own: Option<i64>,
    ) -> Result<Bytes> {
        if own.is_some() {
            return Ok(failure(1613));
        }
        let max = rules::active().mp_team_limit;
        if max != 0 {
            // Serialize the optional global cap only while creating a new team.
            sqlx::query("SELECT pg_advisory_xact_lock(1397117515,2406)")
                .execute(&mut **tx)
                .await?;
            if sqlx::query_scalar::<_, i64>("SELECT count(*) FROM of_native_mp_teams")
                .fetch_one(&mut **tx)
                .await?
                >= i64::from(max)
            {
                return Ok(failure(1637));
            }
        }
        let name = match self.name(&r.team_name, Some(&p.player.name)) {
            Ok(n) => n,
            Err(code) => return Ok(failure(code)),
        };
        let Some(mode) = self.mode(r.mode_id, r.sub_mode_id) else {
            return Ok(failure(12));
        };
        let uid = i64::from(p.player.uid);
        let Some(avatar) = roster::selected(tx, s, p, r.character_id).await? else {
            return Ok(failure(1607));
        };
        let team:Team=sqlx::query_as("INSERT INTO of_native_mp_teams(name,leader,mode,sub) VALUES($1,$2,$3,$4) RETURNING id,name,leader,mode,sub").bind(name).bind(uid).bind(i64::from(r.mode_id)).bind(i64::from(mode.sub)).fetch_one(&mut **tx).await?;
        roster::add(tx, team.0, uid, avatar.character_id).await?;
        Ok(bytes(pb::MpTeamCreateRsp {
            status: 1,
            team_detail: Some(self.detail(tx, s, &team).await?),
        }))
    }
    async fn join(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        r: pb::MpTeamJoinReq,
        own: Option<i64>,
        notices: &mut beacon::Effects,
    ) -> Result<Bytes> {
        if own.is_some() {
            return Ok(failure(1613));
        }
        let uid = i64::from(p.player.uid);
        let Some(team) = self.team(tx, i64::from(r.team_id)).await? else {
            return Ok(failure(1615));
        };
        if rounds::exists(tx, team.0).await? {
            return Ok(failure(1647));
        }
        let inviter:Option<i64>=sqlx::query_scalar("SELECT i.inviter FROM of_native_mp_invites i JOIN of_native_mp_members m ON m.team=i.team AND m.player=i.inviter WHERE i.team=$1 AND i.player=$2 AND i.expires>extract(epoch FROM now())").bind(team.0).bind(uid).fetch_optional(&mut **tx).await?;
        if inviter.is_none() {
            let Some(b) = beacon::get(tx, team.0).await? else {
                return Ok(failure(1637));
            };
            if !matches!(b.status, 1 | 3) || s.location(p) != Some((b.scene_id, b.channel_label)) {
                return Ok(failure(1637));
            }
            if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_mp_kicks WHERE team=$1 AND player=$2 AND expires>extract(epoch FROM now()))").bind(team.0).bind(uid).fetch_one(&mut **tx).await?{return Ok(failure(1616))}
        }
        if roster::blocked(tx, uid, team.2, inviter.unwrap_or(team.2)).await? {
            return Ok(failure(1649));
        }
        let size = roster::ids(tx, team.0).await?.len();
        let base = self.base(&team, size)?;
        if size >= base.max_members as usize {
            return Ok(failure(1610));
        }
        let Some(avatar) = roster::selected(tx, s, p, r.character_id).await? else {
            return Ok(failure(1607));
        };
        roster::add(tx, team.0, uid, avatar.character_id).await?;
        let detail = self.detail(tx, s, &team).await?;
        notices.push(roster::notice(&team, &detail));
        self.refresh(tx, &team, notices, false).await?;
        Ok(bytes(pb::MpTeamJoinRsp {
            status: 1,
            team_detail: Some(detail),
        }))
    }
    async fn modify(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        p: &Peer,
        q: &Packet,
        mut team: Team,
        notices: &mut beacon::Effects,
    ) -> Result<Bytes> {
        let uid = i64::from(p.player.uid);
        let id = team.0 as u32;
        if matches!(q.msg_id, 2419 | 2441 | 2449 | 2451) && uid != team.2 {
            return Ok(failure(1609));
        }
        if q.msg_id == 2431 {
            pb::MpGameStartReq::decode(q.body.clone())?;
            return self.start_round(tx, s, p, &team, notices).await;
        }
        if matches!(q.msg_id, 2501 | 2505 | 2517 | 4700) {
            return self.play(tx, p, q, &team, notices).await;
        }
        if matches!(q.msg_id, 2412 | 2414 | 2419 | 2443 | 2447 | 2449 | 2451)
            && rounds::exists(tx, team.0).await?
        {
            if q.msg_id == 2414 && uid != team.2 {
                return Ok(failure(1609));
            }
            return Ok(failure(1647));
        }
        if q.msg_id == 2414 {
            return self.beacon(tx, s, p, q, &team, notices).await;
        }
        let members = roster::ids(tx, team.0).await?;
        let others = || {
            members
                .iter()
                .copied()
                .filter(|u| *u != p.player.uid)
                .collect::<Vec<_>>()
        };
        Ok(match q.msg_id {
            2422 => {
                let r = pb::MpTeamInfoReq::decode(q.body.clone())?;
                if r.team_id != 0 && r.team_id != id {
                    return Ok(failure(1608));
                }
                bytes(pb::MpTeamInfoRsp {
                    status: 1,
                    team_detail: Some(self.detail(tx, s, &team).await?),
                })
            }
            2443 => {
                let target = pb::MpTeamInviteReq::decode(q.body.clone())?.target_id;
                if sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT FROM of_native_mp_members WHERE player=$1)",
                )
                .bind(i64::from(target))
                .fetch_one(&mut **tx)
                .await?
                {
                    return Ok(failure(1619));
                }
                let Some(receiver) = s.online_peer(target) else {
                    return Ok(failure(1637));
                };
                if roster::blocked(tx, i64::from(target), team.2, uid).await? {
                    return Ok(failure(1649));
                }
                if s.location(&receiver) != s.location(p) {
                    return Ok(failure(1620));
                }
                let kicked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_mp_kicks WHERE team=$1 AND player=$2 AND expires>extract(epoch FROM now()))").bind(team.0).bind(i64::from(target)).fetch_one(&mut **tx).await?;
                if kicked {
                    return Ok(failure(1616));
                }
                let base = self.base(&team, members.len())?;
                if members.len() >= base.max_members as usize {
                    return Ok(failure(1610));
                }
                sqlx::query("DELETE FROM of_native_mp_invites WHERE team=$1 AND expires<=extract(epoch FROM now())").bind(team.0).execute(&mut **tx).await?;
                sqlx::query("INSERT INTO of_native_mp_invites VALUES($1,$2,$3,extract(epoch FROM now())::bigint+120) ON CONFLICT(team,player) DO UPDATE SET inviter=excluded.inviter,expires=excluded.expires").bind(team.0).bind(i64::from(target)).bind(uid).execute(&mut **tx).await?;
                notices.push((
                    vec![target],
                    2454,
                    bytes(pb::MpTeamInviteNotice {
                        status: 1,
                        inviter: p.player.uid,
                        team_base: Some(base),
                    }),
                ));
                bytes(pb::MpTeamInviteRsp { status: 1 })
            }
            2441 => {
                let request = pb::MpTeamRenameReq::decode(q.body.clone())?;
                let name = match self.name(&request.new_name, None) {
                    Ok(v) => v,
                    Err(code) => return Ok(failure(code)),
                };
                if name == team.1 {
                    return Ok(failure(1614));
                }
                sqlx::query("UPDATE of_native_mp_teams SET name=$2 WHERE id=$1")
                    .bind(team.0)
                    .bind(&name)
                    .execute(&mut **tx)
                    .await?;
                notices.push((
                    others(),
                    2460,
                    bytes(pb::MpTeamRenameNotice {
                        status: 1,
                        team_id: id,
                        team_name: name.clone(),
                    }),
                ));
                team.1 = name.clone();
                self.refresh(tx, &team, notices, false).await?;
                bytes(pb::MpTeamRenameRsp {
                    status: 1,
                    team_id: id,
                    new_name: name,
                })
            }
            2419 => {
                let r = pb::MpTeamGameModeChangeReq::decode(q.body.clone())?;
                let Some(mode) = self.mode(r.mode_id, r.sub_mode_id) else {
                    return Ok(failure(12));
                };
                if team.3 == i64::from(r.mode_id) && team.4 == i64::from(mode.sub) {
                    return Ok(failure(1621));
                }
                if members.len() > mode.max as usize {
                    return Ok(failure(1646));
                }
                sqlx::query("UPDATE of_native_mp_teams SET mode=$2,sub=$3 WHERE id=$1")
                    .bind(team.0)
                    .bind(i64::from(r.mode_id))
                    .bind(i64::from(mode.sub))
                    .execute(&mut **tx)
                    .await?;
                self.refresh(tx, &team, notices, true).await?;
                let m = Some(pb::MpGameModeInfo {
                    mode_id: r.mode_id,
                    sub_mode_id: mode.sub,
                    game_mode: mode.play,
                    ..Default::default()
                });
                notices.push((
                    others(),
                    2421,
                    bytes(pb::MpTeamGameModeChangeNotice {
                        status: 1,
                        team_id: id,
                        game_mode: m,
                    }),
                ));
                bytes(pb::MpTeamGameModeChangeRsp {
                    status: 1,
                    team_id: id,
                    game_mode: m,
                })
            }
            2412 => {
                let cid = pb::MpSwapCharacterReq::decode(q.body.clone())?.character_id;
                let Some(avatar) = roster::selected(tx, s, p, cid).await?.filter(|_| cid != 0) else {
                    return Ok(failure(1607));
                };
                let changed = sqlx::query(
                    "UPDATE of_native_mp_members SET avatar=$2 WHERE player=$1 AND avatar<>$2",
                )
                .bind(uid)
                .bind(i64::from(cid))
                .execute(&mut **tx)
                .await?
                .rows_affected();
                if changed == 0 {
                    return Ok(failure(1617));
                }
                notices.push(roster::notice(&team, &self.detail(tx, s, &team).await?));
                self.refresh(tx, &team, notices, false).await?;
                bytes(pb::MpSwapCharacterRsp {
                    status: 1,
                    new_info: Some(pb::MpPlayerInfo {
                        character: Some(avatar),
                    }),
                })
            }
            2449 => {
                let target = pb::MpTeamKickMemberReq::decode(q.body.clone())?.target_id;
                if target == p.player.uid {
                    return Ok(failure(3));
                }
                if !members.contains(&target) {
                    return Ok(failure(1629));
                }
                roster::remove(tx, team.0, i64::from(target)).await?;
                sqlx::query("INSERT INTO of_native_mp_kicks VALUES($1,$2,extract(epoch FROM now())::bigint+$3) ON CONFLICT(team,player) DO UPDATE SET expires=excluded.expires").bind(team.0).bind(i64::from(target)).bind(self.cooldown).execute(&mut **tx).await?;
                notices.push((
                    vec![target],
                    2455,
                    bytes(pb::MpTeamPlayerKickedNotice {
                        status: 1,
                        team_id: id,
                    }),
                ));
                notices.push(roster::notice(&team, &self.detail(tx, s, &team).await?));
                self.refresh(tx, &team, notices, false).await?;
                bytes(pb::MpTeamKickMemberRsp {
                    status: 1,
                    target_id: target,
                })
            }
            2447 => {
                pb::MpTeamQuitReq::decode(q.body.clone())?;
                if uid == team.2 {
                    self.refresh(tx, &team, notices, true).await?;
                }
                roster::remove(tx, team.0, uid).await?;
                if let Some(&successor) = others().first() {
                    if uid == team.2 {
                        team.2 = i64::from(successor);
                        sqlx::query("UPDATE of_native_mp_teams SET leader=$2 WHERE id=$1")
                            .bind(team.0)
                            .bind(team.2)
                            .execute(&mut **tx)
                            .await?;
                    }
                    notices.push(roster::notice(&team, &self.detail(tx, s, &team).await?));
                    self.refresh(tx, &team, notices, false).await?;
                } else {
                    roster::disband(tx, team.0).await?
                }
                bytes(pb::MpTeamQuitRsp {
                    status: 1,
                    team_id: id,
                })
            }
            2451 => {
                pb::MpTeamDismissReq::decode(q.body.clone())?;
                self.refresh(tx, &team, notices, true).await?;
                roster::disband(tx, team.0).await?;
                notices.push((
                    others(),
                    2453,
                    bytes(pb::MpTeamDismissNotice {
                        status: 1,
                        team_id: id,
                    }),
                ));
                failure(1)
            }
            _ => failure(3),
        })
    }
}
fn invalid_char(c: char) -> bool {
    icu_properties::props::GeneralCategoryGroup::Other.contains(
        icu_properties::CodePointMapData::<icu_properties::props::GeneralCategory>::new().get(c),
    )
}
