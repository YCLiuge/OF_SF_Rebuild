/// Seconds on the authored Asia/Shanghai wall clock, based on 1970-01-01.
/// All shipped editions postdate China's final daylight-saving transition.
const DAY: i64 = 86400;
fn months(year: i64) -> [i64; 12] {
    [
        31,
        28 + i64::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}
fn first(year: i64) -> i64 {
    let y = year - 1;
    365 * (year - 1970) + (y / 4 - y / 100 + y / 400) - (1969 / 4 - 1969 / 100 + 1969 / 400)
}
pub(crate) fn parse(s: &str) -> Option<i64> {
    if !s.is_ascii() || (s.len() != 10 && s.len() != 19) {
        return None;
    }
    let get = |i, j| s.get(i..j)?.parse::<i64>().ok();
    let (y, m, d) = (get(0, 4)?, get(5, 7)?, get(8, 10)?);
    if s.get(4..5) != Some("-")
        || s.get(7..8) != Some("-")
        || !(1..=12).contains(&m)
        || !(1..=9999).contains(&y)
    {
        return None;
    }
    let months = months(y);
    if !(1..=months[m as usize - 1]).contains(&d) {
        return None;
    }
    let time = if s.len() == 10 {
        0
    } else {
        let (h, m, s2) = (get(11, 13)?, get(14, 16)?, get(17, 19)?);
        if h >= 24
            || m >= 60
            || s2 >= 60
            || s.get(10..11) != Some(" ")
            || s.get(13..14) != Some(":")
            || s.get(16..17) != Some(":")
        {
            return None;
        }
        h * 3600 + m * 60 + s2
    };
    Some((first(y) + months[..m as usize - 1].iter().sum::<i64>() + d - 1) * DAY + time)
}
pub(crate) fn format(t: i64) -> String {
    let days = t.div_euclid(DAY);
    let seconds = t.rem_euclid(DAY);
    let mut year = 1970 + days * 400 / 146097;
    while first(year) > days {
        year -= 1
    }
    while first(year + 1) <= days {
        year += 1
    }
    let mut left = days - first(year);
    let mut month = 1;
    for n in months(year) {
        if left < n {
            break;
        }
        left -= n;
        month += 1
    }
    format!(
        "{year:04}-{month:02}-{:02} {:02}:{:02}:{:02}",
        left + 1,
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}
pub(in crate::economy) fn periods(now: i64) -> (String, String) {
    let day = (now - 4 * 3600).div_euclid(DAY);
    let monday = day - (day + 3).rem_euclid(7);
    (
        format(day * DAY)[..10].to_owned(),
        format(monday * DAY)[..10].to_owned(),
    )
}
