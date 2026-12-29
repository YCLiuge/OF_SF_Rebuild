use super::*;

pub(super) struct Evaluation {
    best_stars: HashMap<i64, u32>,
    times: [(usize, i64); 3],
    stages: usize,
}

impl Evaluation {
    pub(super) async fn load(tx: &mut Tx<'_>, uid: i64, sid: u32, season: &Season) -> Result<Self> {
        let eligible: Vec<_> = season
            .stages
            .iter()
            .filter(|(_, stage)| !stage.challenge)
            .map(|(&id, _)| i64::from(id))
            .collect();
        let rows: Vec<(i64, i32, i32, i64)> = sqlx::query_as(
            "SELECT did,mode,stars,elapsed FROM of_native_abyss_scores
             WHERE uid=$1 AND season=$2 AND did=ANY($3)
               AND elapsed BETWEEN 1 AND 4294967295 AND mode BETWEEN 0 AND 2",
        )
        .bind(uid)
        .bind(i64::from(sid))
        .bind(&eligible)
        .fetch_all(&mut **tx)
        .await?;
        Ok(Self::from_scores(eligible.len(), rows))
    }

    fn from_scores(stages: usize, rows: Vec<(i64, i32, i32, i64)>) -> Self {
        let mut evaluation = Self {
            best_stars: HashMap::new(),
            times: [(0, 0); 3],
            stages,
        };
        for (did, mode, stars, elapsed) in rows {
            let best = evaluation.best_stars.entry(did).or_default();
            *best = (*best).max(stars.clamp(0, 3) as u32);
            let (cleared, total) = &mut evaluation.times[mode as usize];
            *cleared += 1;
            *total += elapsed;
        }
        evaluation
    }

    pub(super) fn count(&self, goal: &Goal) -> u32 {
        match goal.kind {
            58 => self.best_stars.values().sum(),
            59 => self.best_stars.len() as u32,
            60 => u32::from(
                self.stages != 0
                    && self.times.iter().any(|&(cleared, total)| {
                        cleared == self.stages
                            && goal.params.first().is_some_and(|v| total < i64::from(*v))
                    }),
            ),
            _ => 0,
        }
    }

    pub(super) fn score_goals(&self, season: &Season) -> Vec<pb::Achieve> {
        // Rotating seasons reuse the same achievement IDs. Project zeroes
        // from the current season too, never persist them as lifetime totals.
        season
            .goals
            .iter()
            .filter(|(_, goal)| matches!(goal.kind, 58..=60))
            .filter_map(|(&id, goal)| {
                let count = self.count(goal).min(goal.target);
                (count != 0 || season.start != 0).then_some(pb::Achieve {
                    achieve_id: id,
                    count: u64::from(count),
                })
            })
            .collect()
    }
}

pub(super) fn notice(frames: &mut Frames, achieves: Vec<pb::Achieve>) {
    if !achieves.is_empty() {
        frames.push((
            1720,
            0,
            pb::AchieveNotice {
                status: 1,
                achieves,
            }
            .encode_to_vec(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(kind: u32, target: u32, params: &[u32]) -> Goal {
        Goal { kind, params: params.to_vec(), target, reward: 1 }
    }

    #[test]
    fn rotating_notices_use_the_same_distinct_floors_and_single_mode_time_as_claims() {
        let season = Season {
            start: 1,
            end: i64::MAX,
            stages: BTreeMap::new(),
            goals: BTreeMap::from([
                (17100101, goal(59, 1, &[])),
                (17100103, goal(59, 3, &[])),
                (17100108, goal(60, 1, &[500_000])),
                (17203001, goal(6, 1, &[99033004])),
            ]),
        };
        let counts = |rows| {
            let evaluation = Evaluation::from_scores(3, rows);
            let mut frames = vec![];
            notice(&mut frames, evaluation.score_goals(&season));
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].0, 1720);
            let progress = pb::AchieveNotice::decode(frames[0].2.as_slice()).unwrap();
            assert_eq!(progress.status, 1);
            assert_eq!(progress.achieves.len(), 3);
            progress.achieves.iter().map(|g| g.count).collect::<Vec<_>>()
        };
        assert_eq!(counts(vec![]), [0, 0, 0]);
        let mut rows = vec![(1, 0, 3, 150_000), (1, 1, 3, 90_000), (2, 0, 3, 150_000)];
        assert_eq!(counts(rows.clone()), [1, 2, 0]);
        rows.push((3, 1, 3, 100_000));
        assert_eq!(counts(rows.clone()), [1, 3, 0]);
        rows.push((3, 0, 2, 200_000));
        assert_eq!(counts(rows.clone()), [1, 3, 0]);
        rows.last_mut().unwrap().3 -= 1;
        assert_eq!(counts(rows), [1, 3, 1]);
    }

    #[test]
    fn permanent_star_notices_keep_one_best_per_floor() {
        let season = Season {
            start: 0,
            end: i64::MAX,
            stages: BTreeMap::new(),
            goals: BTreeMap::from([
                (17020001, goal(58, 3, &[])),
                (17020002, goal(58, 6, &[])),
            ]),
        };
        assert!(Evaluation::from_scores(12, vec![]).score_goals(&season).is_empty());
        let evaluation = Evaluation::from_scores(12, vec![(1, 0, 2, 150_000), (1, 1, 3, 80_000), (2, 0, 1, 200_000)]);
        let counts = evaluation.score_goals(&season);
        assert_eq!((counts[0].count, counts[1].count), (3, 4));
    }
}
