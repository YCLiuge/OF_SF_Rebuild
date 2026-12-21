//! BP (item 11) refills at the configured China-time reset, independently
//! of both stamina regeneration and paid refill counters.
use super::{config, invalid, now, operation_session, pb, put, Ordering, Peer, PgPool, Trade, Tx};
use crate::economy::shop::calendar;
use prost::Message;

const DAY: i64 = 86_400;

#[derive(Clone, Copy)]
pub(super) struct Cycle {
    start: i64,
    local_date: i64,
}

impl Cycle {
    fn at(stamp: i64, reset_hour: i64) -> Self {
        let offset = (8 - reset_hour) * 3600;
        let local_date = (stamp + offset).div_euclid(DAY) * DAY;
        Self {
            start: local_date - offset,
            local_date,
        }
    }

    pub(super) fn current() -> Result<Self, sqlx::Error> {
        Ok(Self::at(now(), config()?.refresh_hour))
    }

    pub(super) fn arm(self, p: &Peer) {
        p.energy_check_after
            .store(self.start + DAY, Ordering::Release);
    }

    fn label(self) -> String {
        let mut date = calendar::format(self.local_date);
        date.truncate(10);
        date
    }
}

// The caller holds the role's operation_session lock. Record full and excess
// balances too: spending later today must not earn a second refill.
pub(super) async fn settle(
    tx: &mut Tx<'_>,
    uid: i64,
    cycle: Cycle,
) -> Result<Option<pb::PackNotice>, sqlx::Error> {
    let (level, previous, mark): (i32, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT p.level,
            CASE WHEN p.last_join > 0 AND (p.profile_played OR p.source_local_uid IS NULL
                      OR p.last_join <> p.registered_at) THEN p.last_join END,
            r.value FROM of_native_players p LEFT JOIN of_native_recovery r
                ON r.uid=p.uid AND r.kind='energy_reset' AND r.key='11' WHERE p.uid=$1",
    )
    .bind(uid)
    .fetch_one(&mut **tx)
    .await?;
    let last = mark.as_deref().and_then(calendar::parse);
    if last.is_some_and(|d| d >= cycle.local_date) {
        return Ok(None);
    }
    let due = last.is_some() || previous.is_some_and(|joined| joined < cycle.start);
    put(tx, uid, "energy_reset", "11", cycle.label()).await?;
    let max = config()?.caps.get(&level).map_or(0, |v| v[1]);
    if !due || max <= 0 {
        return Ok(None);
    }
    let mut inventory = Trade::load_raw(tx, uid, &[11]).await?;
    let held = inventory.balance(11);
    if held >= max {
        return Ok(None);
    }
    inventory
        .change(11, max - held)
        .map_err(|_| invalid("invalid energy balance"))?;
    inventory.save(tx, uid).await.map(Some)
}

/// Shared by the first gameplay request or heartbeat after reset. The normal
/// path only checks a per-session deadline and never takes a database lock.
pub(crate) async fn refresh(pool: &PgPool, p: &Peer) -> anyhow::Result<()> {
    let deadline = p.energy_check_after.load(Ordering::Acquire);
    // Some clients query BP before requesting PlayerMainData on reconnect.
    if now() < deadline {
        return Ok(());
    }
    let uid = i64::from(p.player.uid);
    let mut tx = pool.begin().await?;
    operation_session(&mut tx, uid, p.player.epoch).await?;
    let cycle = Cycle::current()?;
    let pack = settle(&mut tx, uid, cycle).await?;
    tx.commit().await?;
    cycle.arm(p);
    if let Some(changes) = pack {
        p.send(1400, 0, changes.encode_to_vec().into())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bp_reset_is_five_in_china_even_across_year_boundary() {
        let reset = calendar::parse("2026-12-31 21:00:00").unwrap();
        let before = Cycle::at(reset - 1, 5);
        let after = Cycle::at(reset, 5);
        assert_eq!(before.label(), "2026-12-31");
        assert_eq!(after.label(), "2027-01-01");
        assert_eq!(before.start + DAY, after.start);
        assert_eq!(after.start, reset);
        assert_eq!(Cycle::at(reset + DAY - 1, 5).start, reset);
        assert_eq!(Cycle::at(reset - 3600, 4).start, reset - 3600);
    }
}
