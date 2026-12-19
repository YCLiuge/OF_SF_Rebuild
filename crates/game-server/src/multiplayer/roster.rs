use super::*;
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
pub(super) async fn avatar(
    tx: &mut Tx<'_>,
    uid: i64,
    requested: u32,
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
    let item: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT payload FROM of_native_econ_characters WHERE uid=$1 AND character_id=$2",
    )
    .bind(uid)
    .bind(i64::from(id))
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(b) = item {
        Ok(Some(pb::Character::decode(b.as_slice())?))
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
                avatar(tx, uid, cid)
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
