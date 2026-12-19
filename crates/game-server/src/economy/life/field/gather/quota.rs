//! Scene and group quotas advance together inside the caller's player transaction.
use super::{pb, Limit, Tx};

pub(super) struct Quota {
    uid: i64,
    sid: u32,
    day: i64,
    counts: [pb::GatherLimit; 2],
}

impl Quota {
    pub(super) async fn load(
        tx: &mut Tx<'_>,
        uid: i64,
        sid: u32,
        kind: u32,
        now: i64,
    ) -> Result<Self, sqlx::Error> {
        // operation_session serializes both counters for this character.
        let rows: Vec<(i32, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT scope,total,day,used,lucky FROM of_native_gather_counts
         WHERE uid=$1 AND kind=$2 AND ((scope=0 AND place=$3) OR (scope=1 AND place=0))",
        )
        .bind(uid)
        .bind(kind as i32)
        .bind(i64::from(sid))
        .fetch_all(&mut **tx)
        .await?;
        let mut counts = [pb::GatherLimit {
            gather_type: kind,
            ..Default::default()
        }; 2];
        for (scope, total, saved_day, used, lucky) in rows {
            let count = &mut counts[scope as usize];
            count.gather_num = total as u32;
            if saved_day == now {
                count.gather_limit_num = used as u32;
                count.lucky_gather_limit_num = lucky as u32;
            }
        }

        Ok(Self {
            uid,
            sid,
            day: now,
            counts,
        })
    }

    /// None means the normal allowance is exhausted. A missed bonus still
    /// grants normal materials when either bonus allowance runs out.
    pub(super) fn try_gather(
        &mut self,
        scene: Limit,
        group: Limit,
        mut bonus: bool,
    ) -> Option<bool> {
        for (count, (limit, bonus_limit)) in self.counts.iter().zip([scene, group]) {
            if count.gather_limit_num >= limit {
                return None;
            }
            bonus &= count.lucky_gather_limit_num < bonus_limit;
        }
        for count in &mut self.counts {
            count.gather_num = count.gather_num.saturating_add(1);
            count.gather_limit_num += 1;
            count.lucky_gather_limit_num += u32::from(bonus);
        }
        Some(bonus)
    }

    pub(super) async fn save(self, tx: &mut Tx<'_>) -> Result<[pb::GatherLimit; 2], sqlx::Error> {
        let Self {
            uid,
            sid,
            day: now,
            counts,
        } = self;
        let [local, group] = counts;
        let kind = local.gather_type;
        sqlx::query(
            "INSERT INTO of_native_gather_counts(uid,scope,place,kind,total,day,used,lucky)
         VALUES ($1,0,$2,$3,$4,$5,$6,$7), ($1,1,0,$3,$8,$5,$9,$10)
         ON CONFLICT(uid,scope,place,kind) DO UPDATE SET
         total=excluded.total,day=excluded.day,used=excluded.used,lucky=excluded.lucky",
        )
        .bind(uid)
        .bind(i64::from(sid))
        .bind(kind as i32)
        .bind(i64::from(local.gather_num))
        .bind(now)
        .bind(i64::from(local.gather_limit_num))
        .bind(i64::from(local.lucky_gather_limit_num))
        .bind(i64::from(group.gather_num))
        .bind(i64::from(group.gather_limit_num))
        .bind(i64::from(group.lucky_gather_limit_num))
        .execute(&mut **tx)
        .await?;

        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn either_scope_can_downgrade_or_block_without_partial_charges() {
        for exhausted in 0..2 {
            let mut q = Quota {
                uid: 1,
                sid: 1,
                day: 0,
                counts: Default::default(),
            };
            let mut limits = [(5, 3); 2];
            limits[exhausted] = (2, 1);
            let mut gather = || q.try_gather(limits[0], limits[1], true);
            assert_eq!(gather(), Some(true));
            assert_eq!(gather(), Some(false));
            assert_eq!(gather(), None);
            for count in q.counts {
                assert_eq!(
                    (
                        count.gather_num,
                        count.gather_limit_num,
                        count.lucky_gather_limit_num
                    ),
                    (2, 2, 1)
                );
            }
        }
    }
}
