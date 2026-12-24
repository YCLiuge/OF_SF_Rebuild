use super::*;
use crate::profile::roster::{explorer_enabled, EXPLORER};

fn starter() -> &'static HashMap<u32, pb::Character> {
    static START: OnceLock<HashMap<u32, pb::Character>> = OnceLock::new();
    START.get_or_init(|| {
        pb::PlayerMainDataRsp::decode(include_bytes!("../../content/starter-main.pb").as_slice())
            .expect("bundled roster")
            .characters
            .into_iter()
            .map(|v| (v.character_id, v))
            .collect()
    })
}
// An explicit choice requires support on the selecting socket. With no
// choice, an older client may have logged in with a repaired party while
// the saved leader remains the optional explorer. Use the live leader then
// and still look up the owner's real character, never a relabelled copy.
fn selection(
    id: u32,
    explicit: bool,
    label: &str,
    live_lead: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    if id != EXPLORER || explorer_enabled(label) {
        return Some(id);
    }
    if explicit {
        return None;
    }
    live_lead().filter(|&lead| lead != 0 && lead != EXPLORER)
}

#[test]
fn explorer_selection_obeys_the_session_without_modifying_the_saved_party() {
    let no_lookup = || -> Option<u32> { panic!("unexpected scene read") };
    for label in ["", "5099-03-01-06-20-14"] {
        assert_eq!(selection(EXPLORER, true, label, no_lookup), None);
        assert_eq!(selection(EXPLORER, false, label, || Some(101002)), Some(101002));
        assert_eq!(selection(EXPLORER, false, label, || Some(EXPLORER)), None);
        assert_eq!(selection(EXPLORER, false, label, || None), None);
        assert_eq!(selection(101001, true, label, no_lookup), Some(101001));
    }
    for explicit in [false, true] {
        assert_eq!(selection(EXPLORER, explicit, "5099-03-01-06-20-13", no_lookup), Some(EXPLORER));
    }
}

pub(super) async fn selected(
    tx: &mut Tx<'_>,
    scene: &Scene,
    peer: &Peer,
    requested: u32,
) -> Result<Option<pb::Character>> {
    avatar(tx, i64::from(peer.player.uid), requested, Some((scene, peer))).await
}

async fn avatar(
    tx: &mut Tx<'_>,
    uid: i64,
    requested: u32,
    selecting: Option<(&Scene, &Peer)>,
) -> Result<Option<pb::Character>> {
    let (party, profile): (Option<Vec<u8>>, Option<Vec<u8>>) =
        sqlx::query_as("SELECT party,main_snapshot FROM of_native_players WHERE uid=$1")
            .bind(uid)
            .fetch_one(&mut **tx)
            .await?;
    let id = if requested != 0 {
        requested
    } else if let Some(b) = party {
        pb::Team::decode(b.as_slice())?.char1
    } else if let Some(b) = &profile {
        pb::PlayerMainDataRsp::decode(b.as_slice())?
            .team
            .unwrap_or_default()
            .char1
    } else {
        101001
    };
    // Read existing members verbatim. Their appearance is projected only
    // when the recipient of the team snapshot or update is known.
    let id = if let Some((scene, peer)) = selecting {
        let live_lead = || Some(scene.actor_snapshot(peer)?.team?.char1?.char_id);
        let Some(id) = selection(id, requested != 0, &peer.resource_version, live_lead) else {
            return Ok(None);
        };
        id
    } else {
        id
    };
    let item: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=$2",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(b) = item {
        let character = pb::Character::decode(b.as_slice())?;
        Ok((character.character_id == id).then_some(character))
    } else if let Some(b) = profile {
        Ok(pb::PlayerMainDataRsp::decode(b.as_slice())?
            .characters
            .into_iter()
            .find(|v| v.character_id == id))
    } else {
        Ok(starter().get(&id).cloned())
    }
}
pub(super) async fn add(tx: &mut Tx<'_>, team: i64, uid: i64, avatar: u32) -> Result<()> {
    sqlx::query("INSERT INTO of_native_mp_members(team,player,avatar) VALUES($1,$2,$3)")
        .bind(team)
        .bind(uid)
        .bind(i64::from(avatar))
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM of_native_mp_invites WHERE player=$1")
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(super) async fn remove(tx: &mut Tx<'_>, team: i64, uid: i64) -> Result<()> {
    sqlx::query("DELETE FROM of_native_mp_members WHERE team=$1 AND player=$2")
        .bind(team)
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM of_native_mp_invites WHERE team=$1 AND (player=$2 OR inviter=$2)")
        .bind(team)
        .bind(uid)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(super) async fn disband(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    sqlx::query("DELETE FROM of_native_mp_teams WHERE id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(super) async fn ids(tx: &mut Tx<'_>, id: i64) -> Result<Vec<u32>> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT player FROM of_native_mp_members WHERE team=$1 ORDER BY joined",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .map(|n| n as u32)
    .collect())
}
pub(super) async fn blocked(tx: &mut Tx<'_>, uid: i64, leader: i64, inviter: i64) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_friends WHERE status=3 AND ((owner=$1 AND other_uid IN($2,$3)) OR (other_uid=$1 AND owner IN($2,$3))))").bind(uid).bind(leader).bind(inviter).fetch_one(&mut **tx).await?)
}
pub(super) fn notice(team: &Team, d: &pb::MpTeamDetail) -> Notice {
    let m = d.members.as_ref().unwrap();
    (
        m.members.keys().copied().collect(),
        2458,
        bytes(pb::MpTeamMemberNotice {
            status: 1,
            team_id: team.0 as u32,
            members: Some(m.clone()),
        }),
    )
}
impl Teams {
    pub(super) fn base(&self, t: &Team, size: usize) -> Result<pb::MpTeamBase> {
        let m = self
            .mode(t.3 as u32, t.4 as u32)
            .context("missing team mode")?;
        Ok(pb::MpTeamBase {
            mode_info: Some(pb::MpGameModeInfo {
                mode_id: t.3 as u32,
                sub_mode_id: m.sub,
                game_mode: m.play,
                ..Default::default()
            }),
            team_id: u32::try_from(t.0)?,
            team_name: t.1.clone(),
            current_members: size as u32,
            max_members: rules::active().mp_team_members.min(m.max).max(size as u32),
        })
    }
    pub(super) async fn detail(
        &self,
        tx: &mut Tx<'_>,
        s: &Scene,
        t: &Team,
    ) -> Result<pb::MpTeamDetail> {
        let sql=format!("SELECT {},m.avatar,c.payload,p.main_snapshot IS NULL AS fresh FROM of_native_mp_members m JOIN of_native_players p ON p.uid=m.player LEFT JOIN of_native_econ_characters c ON c.uid=m.player AND c.character_id=m.avatar WHERE m.team=$1 ORDER BY m.joined",crate::social::FIELDS);
        let rows = sqlx::query(&sql).bind(t.0).fetch_all(&mut **tx).await?;
        let base = self.base(t, rows.len())?;
        let mut members = HashMap::new();
        for row in rows {
            let uid = row.get::<i64, _>("uid");
            let cid = row.get::<i64, _>("avatar") as u32;
            let character = if let Some(b) = row.get::<Option<Vec<u8>>, _>("payload") {
                pb::Character::decode(b.as_slice())?
            } else if row.get::<bool, _>("fresh") {
                starter()
                    .get(&cid)
                    .context("missing starter team member")?
                    .clone()
            } else {
                avatar(tx, uid, cid, None)
                    .await?
                    .context("missing imported team member")?
            };
            let info = crate::social::brief(&row, s, None)?;
            members.insert(
                uid as u32,
                pb::MpPlayer {
                    player_id: uid as u32,
                    player_brief: Some(info),
                    player_info: Some(pb::MpPlayerInfo {
                        character: Some(character),
                    }),
                },
            );
        }
        Ok(pb::MpTeamDetail {
            base: Some(base),
            members: Some(pb::MpTeamMembers {
                leader: t.2 as u32,
                members,
            }),
        })
    }
}
