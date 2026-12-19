use super::*;

/// Specializations of the player's saved overworld party. Dungeon lineups and
/// equipped instances can change separately, so neither is used for drops.
#[derive(Clone, Copy, Default)]
pub(crate) struct WeaponAffinity([Option<u32>; 3]);

impl WeaponAffinity {
    const PREFERRED_OUT_OF_FIVE: u32 = 2;

    pub(crate) fn from_saved(party: Option<&[u8]>, legacy_team: Option<pb::Team>) -> Result<Self> {
        let team = party
            .map(pb::Team::decode)
            .transpose()?
            .or(legacy_team)
            .unwrap_or(pb::Team { char1: 101001, ..Default::default() });
        Ok(Self([team.char1, team.char2, team.char3].map(crate::economy::preferred_weapon_type)))
    }

    pub(crate) async fn load(tx: &mut Tx<'_>, uid: i64) -> Result<Self> {
        let (party, snapshot): (Option<Vec<u8>>, Option<Vec<u8>>) = sqlx::query_as(
            "SELECT party, CASE WHEN party IS NULL THEN main_snapshot END
             FROM of_native_players WHERE uid=$1",
        )
        .bind(uid)
        .fetch_one(&mut **tx)
        .await?;
        let legacy_team = snapshot
            .as_deref()
            .map(pb::PlayerMainDataRsp::decode)
            .transpose()?
            .and_then(|profile| profile.team);
        Self::from_saved(party.as_deref(), legacy_team)
    }

    pub(super) fn choose<'a>(
        &self,
        initial: Candidate<'a>,
        choices: impl Iterator<Item = Candidate<'a>> + Clone,
        rng: &mut impl Rng,
    ) -> Candidate<'a> {
        if initial.gear.weapon_type.is_none() || self.0.iter().all(Option::is_none) {
            return initial;
        }
        let choices = choices.filter(|v| v.gear.quality == initial.gear.quality && v.gear.weapon_type.is_some());
        let matches = |v: &Candidate<'a>| self.0.contains(&v.gear.weapon_type);
        let (preferred, total) = choices.clone().fold((0usize, 0usize), |(preferred, total), v| {
            (preferred + usize::from(matches(&v)), total + 1)
        });
        if preferred == 0 || preferred * 5 >= total * Self::PREFERRED_OUT_OF_FIVE as usize {
            return initial;
        }
        // Apply the preference after the pre-existing quality and category roll.
        // Empty or already larger shares keep the original template choice.
        let prefer = rng.gen_ratio(Self::PREFERRED_OUT_OF_FIVE, 5);
        let count = if prefer { preferred } else { total - preferred };
        choices.filter(|v| matches(v) == prefer).nth(rng.gen_range(0..count)).unwrap_or(initial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn preference_shares_one_forty_percent_bucket_within_a_quality() {
        let gear = [
            (Some(0), 2), (Some(0), 2), (Some(16), 2), (Some(11), 2),
            (Some(2), 2), (Some(1), 2), (Some(3), 2), (Some(10), 2),
            (Some(0), 1), (None, 2),
        ].into_iter().enumerate().map(|(i, (weapon_type, quality))| Gear {
            id: i as u32,
            tag: if weapon_type.is_some() { 2 } else { 3 },
            weapon_type,
            combat_weapon: weapon_type.is_some(),
            quality,
            levels: vec![49],
        }).collect::<Vec<_>>();
        let choices = gear.iter().filter_map(|gear| gear.in_band((40, 49))).collect::<Vec<_>>();
        let mut rng = StdRng::seed_from_u64(41);
        for specialists in [[Some(0), None, None], [Some(0), Some(0), None], [Some(0), Some(16), None]] {
            let affinity = WeaponAffinity(specialists);
            let mut preferred = 0;
            for _ in 0..30_000 {
                let initial = *choices[..8].choose(&mut rng).unwrap();
                let picked = affinity.choose(initial, choices.iter().copied(), &mut rng);
                assert_eq!((picked.gear.tag, picked.gear.quality, picked.levels), (2, 2, &[49][..]));
                preferred += u32::from(specialists.contains(&picked.gear.weapon_type));
            }
            assert!((11_700..=12_300).contains(&preferred), "{specialists:?}: {preferred}");
        }
        assert_eq!(WeaponAffinity::default().choose(choices[0], choices.iter().copied(), &mut rng).gear.id, 0);
        let affinity = WeaponAffinity([Some(0), Some(16), None]);
        assert_eq!(affinity.choose(choices[9], choices.iter().copied(), &mut rng).gear.tag, 3);
        // Three of the first five eligible weapons are preferred. Every
        // possible initial result is preserved, including the unpreferred ones.
        for &initial in &choices[..5] {
            assert_eq!(affinity.choose(initial, choices[..5].iter().copied(), &mut rng).gear.id, initial.gear.id);
        }
        for only in [&choices[..2], &choices[3..5]] {
            let initial = only[0];
            assert_eq!(affinity.choose(initial, only.iter().copied(), &mut rng).gear.id, initial.gear.id);
        }
    }
}
