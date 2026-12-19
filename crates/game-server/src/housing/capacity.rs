//! A home shares one point budget, but each player has their own item count.
use super::{pb, Housing, Result, Tx};

pub(super) struct HomeCapacity {
    pub used: i64,
    pub limit: u32,
    player_count: i64,
    player_points: i64,
    count_limit: Option<u32>,
}

impl HomeCapacity {
    pub fn add(&self, points: i32) -> Result<i64, pb::StatusCode> {
        self.change(1, i64::from(points))
    }

    pub fn replace(&self, count: i64, points: i64) -> Result<i64, pb::StatusCode> {
        self.change(count - self.player_count, points - self.player_points)
    }

    // After a limit reduction, preserving or reducing an existing layout is safe.
    fn change(&self, count_delta: i64, point_delta: i64) -> Result<i64, pb::StatusCode> {
        if count_delta > 0
            && self
                .count_limit
                .is_some_and(|max| self.player_count + count_delta > i64::from(max))
        {
            return Err(pb::StatusCode::CantRepeatedPlacedInOtherChannel);
        }
        let after = self.used + point_delta;
        if point_delta > 0 && after > i64::from(self.limit) {
            return Err(pb::StatusCode::FurnitureNumLimit);
        }
        Ok(after)
    }
}

impl Housing {
    /// Read one consistent snapshot. Writers hold the existing room transaction lock.
    pub(super) async fn home_capacity(
        &self,
        tx: &mut Tx<'_>,
        owner: i64,
        player: i64,
    ) -> Result<HomeCapacity> {
        let rules = crate::management::rules::active();
        let (used, player_count, player_points, imported, level): (i64, i64, i64, i32, i64) =
            sqlx::query_as(
                "SELECT coalesce(sum(points), 0),
                        count(*) FILTER (WHERE player=$2),
                        coalesce(sum(points) FILTER (WHERE player=$2), 0),
                        coalesce((SELECT bonus_points FROM of_native_homes WHERE uid=$1), 0),
                        coalesce((SELECT level + (due>0 AND due<=extract(epoch FROM transaction_timestamp()))::int
                                  FROM of_native_life_study WHERE uid=$1 AND kind=3 AND skill=34200), 0)
                 FROM of_native_home_furniture WHERE room=$1",
            )
            .bind(owner)
            .bind(player)
            .fetch_one(&mut **tx)
            .await?;
        // A migrated save can include the same expansion both as a snapshot and as a learned skill.
        let bonus = crate::economy::life::garden_point_bonus(level).max(imported.max(0) as u32);
        Ok(HomeCapacity {
            used,
            limit: rules.home_furniture_budget(self.home_base_points, bonus),
            player_count,
            player_points,
            count_limit: if owner == player {
                (rules.home_furniture_limit != 0).then_some(rules.home_furniture_limit)
            } else {
                Some(rules.visitor_furniture_limit)
            },
        })
    }
}
