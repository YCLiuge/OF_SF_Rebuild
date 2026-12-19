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
        let mut evaluation = Self {
            best_stars: HashMap::new(),
            times: [(0, 0); 3],
            stages: eligible.len(),
        };
        for (did, mode, stars, elapsed) in rows {
            let best = evaluation.best_stars.entry(did).or_default();
            *best = (*best).max(stars.clamp(0, 3) as u32);
            let (cleared, total) = &mut evaluation.times[mode as usize];
            *cleared += 1;
            *total += elapsed;
        }
        Ok(evaluation)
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

    pub(super) fn stable_star_goals(&self, season: &Season) -> Vec<pb::Achieve> {
        let stars = self.best_stars.values().sum::<u32>();
        season
            .goals
            .iter()
            .filter_map(move |(&id, goal)| {
                (goal.kind == 58 && stars != 0).then_some(pb::Achieve {
                    achieve_id: id,
                    count: u64::from(stars.min(goal.target)),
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
