//! Shared 05:00 UTC+8 reset boundary for exploration, gathering and prayer.
//! Event calendars with their own authored reset times stay separate.
const DAY: i64 = 86_400;
const SHIFT: i64 = (8 - 5) * 3600;

fn at(unix: i64) -> i64 {
    (unix + SHIFT).div_euclid(DAY)
}

pub(crate) fn today() -> i64 {
    at(super::recovery::now())
}

pub(super) fn next_reset() -> i64 {
    (today() + 1) * DAY - SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resets_at_five_in_china() {
        let midnight_utc = 20_800 * 86_400;
        let reset = midnight_utc - 3 * 3600;
        assert_eq!(at(reset - 1), 20_799);
        assert_eq!(at(reset), 20_800);
        assert_eq!(at(reset + 86_399), 20_800);
        assert_eq!(at(reset + 86_400), 20_801);
    }
}
