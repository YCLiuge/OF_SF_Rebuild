use super::*;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    LazyLock, RwLock,
};
static BOARD: LazyLock<RwLock<HashMap<u32, u32>>> = LazyLock::new(Default::default);
static CHECK: AtomicI64 = AtomicI64::new(0);
pub(crate) fn current(uid: u32) -> u32 {
    BOARD.read().unwrap().get(&uid).copied().unwrap_or_default()
}
pub(super) async fn ranks(
    tx: &mut Tx<'_>,
    sid: u32,
    mode: i32,
    eligible: &[i64],
) -> Result<Vec<(i64, i64)>> {
    if eligible.is_empty() {
        return Ok(vec![]);
    }
    Ok(sqlx::query_as("SELECT a.uid,sum(a.elapsed)::bigint FROM of_native_abyss_scores a JOIN of_native_players p ON p.uid=a.uid WHERE a.season=$1 AND a.mode=$2 AND a.did=ANY($3) AND a.elapsed BETWEEN 1 AND 4294967295 AND (p.hide_value&4)=0 GROUP BY a.uid HAVING count(*)=$4 ORDER BY sum(a.elapsed),a.uid LIMIT 50").bind(i64::from(sid)).bind(mode).bind(eligible).bind(eligible.len() as i64).fetch_all(&mut **tx).await?)
}
impl Catalog {
    pub(crate) async fn refresh_titles(&self, db: &PgPool, scene: &Scene) -> Result<()> {
        let now = stamp();
        if CHECK.load(Ordering::Relaxed) > now {
            return Ok(());
        }
        let latest = if let Some((&sid, season)) = self
            .abyss
            .seasons
            .iter()
            .find(|(_, v)| v.start > 0 && v.active())
        {
            let mut tx = db.begin().await?;
            let eligible: Vec<_> = season
                .stages
                .iter()
                .filter(|(_, m)| m.permits(2))
                .map(|(&d, _)| i64::from(d))
                .collect();
            let list = ranks(&mut tx, sid, 2, &eligible).await?;
            tx.commit().await?;
            list.into_iter()
                .enumerate()
                .map(|(i, (uid, _))| (uid as u32, i as u32 + 1))
                .collect()
        } else {
            HashMap::new()
        };
        let changes = {
            let mut b = BOARD.write().unwrap();
            let mut changes = Vec::new();
            for (&uid, &rank) in &latest {
                if b.get(&uid) != Some(&rank) {
                    changes.push((uid, rank));
                }
            }
            changes.extend(
                b.keys()
                    .filter(|u| !latest.contains_key(*u))
                    .map(|u| (*u, 0)),
            );
            *b = latest;
            changes
        };
        CHECK.store(now + 60, Ordering::Relaxed);
        for (uid, rank) in changes {
            if let Some(peer) = scene.online_peer(uid) {
                let _ = response(
                    &peer,
                    2648,
                    0,
                    pb::AbyssServerRankNotice { status: 1, rank },
                );
                let _ = scene.update_actor(&peer, 24, |a| a.abyss_rank = rank);
            }
        }
        Ok(())
    }
}
