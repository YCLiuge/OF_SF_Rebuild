//! Original client TextAsset date fields on the authored China Standard Time clock.
use super::recipe::Dates;
use crate::economy::calendar::{format, parse};
use crate::management::calendar::permanent_entrances;
use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type Interval = (i64, i64);
type Windows = BTreeMap<u32, Interval>;
const FESTIVALS: [u32; 2] = [260326150, 260815150];
const KOI: u32 = 260326180;
const OFF: Interval = (946684800, 946684801);
const PERMANENT: Interval = (1577836800, 4102444799);

#[derive(Deserialize)]
#[serde(try_from = "String")]
struct Stamp(i64);
impl TryFrom<String> for Stamp {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        parse(&s).map(Self).ok_or("invalid calendar timestamp")
    }
}

#[derive(Default)]
struct Series {
    stock: Windows,
    first: i64,
    last: i64,
}
impl<'de> Deserialize<'de> for Series {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let rows = Vec::<(u32, Stamp, Stamp)>::deserialize(d)?;
        let stock: Windows = rows
            .into_iter()
            .map(|(id, a, b)| (id, (a.0, b.0)))
            .collect();
        Ok(Self::new(stock))
    }
}
impl Series {
    fn new(stock: Windows) -> Self {
        let first = stock.values().map(|w| w.0).min().unwrap_or(0);
        let last = stock.values().map(|w| w.1).max().unwrap_or(0);
        Self { stock, first, last }
    }
    fn shift(&self, now: i64) -> i64 {
        if now <= self.last || self.stock.is_empty() {
            return 0;
        }
        let period = self.last - self.first + 1;
        (now - self.first) / period * period
    }
    fn replay(&self, now: i64) -> Windows {
        let shift = self.shift(now);
        if shift == 0 {
            return Windows::new();
        }
        self.stock
            .iter()
            .map(|(&id, &(a, b))| (id, (a + shift, b + shift)))
            .collect()
    }
    fn current(&self, now: i64) -> u32 {
        let t = now - self.shift(now);
        self.stock
            .iter()
            .find(|(_, w)| w.0 <= t && t <= w.1)
            .map_or(0, |(&id, _)| id)
    }
}

#[derive(Deserialize)]
pub(super) struct Metadata {
    national: bool,
    theme_alias: BTreeMap<u32, u32>,
    activity_series: BTreeMap<String, Series>,
    themes: Series,
    arcades: Series,
    blessings: Series,
    controlled: BTreeSet<u32>,
    passes: BTreeSet<u32>,
    photo: BTreeMap<u32, Option<i64>>,
    markets: BTreeMap<u32, u32>,
    koi_seconds: i64,
    wheels: Vec<u32>,
    steam_shared: Vec<u32>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Plan {
    theme: Option<u32>,
    arcade: u32,
    activities: Vec<u32>,
    opens_at: Option<Stamp>,
    closes_at: Option<Stamp>,
    activity_mode: String,
    preferred_events: Vec<u32>,
    blessings: Vec<Blessing>,
}
#[derive(Deserialize)]
struct Blessing {
    id: u32,
    enabled: bool,
    opens_at: Option<Stamp>,
    closes_at: Option<Stamp>,
}

fn pair(out: &mut Dates, sheet: &str, id: u32, (start, end): Interval) {
    out.insert((sheet.to_owned(), id), vec![format(start), format(end)]);
}
fn deadline(out: &mut Dates, sheet: &str, id: u32, w: Interval, offset: Option<i64>) {
    let limit = if w == PERMANENT {
        w.1
    } else {
        offset.map_or(w.1, |s| w.1.min(w.0 + s))
    };
    out.insert((sheet.to_owned(), id), vec![format(limit)]);
}
fn rotate_themes(meta: &Metadata, now: i64, out: &mut Dates) {
    let mut slots: BTreeMap<u32, Vec<Interval>> = BTreeMap::new();
    for (id, w) in meta.themes.replay(now) {
        slots
            .entry(*meta.theme_alias.get(&id).unwrap_or(&id))
            .or_default()
            .push(w);
    }
    for (id, intervals) in slots {
        let selected = intervals
            .iter()
            .filter(|w| w.0 <= now && now <= w.1)
            .max()
            .or_else(|| intervals.iter().filter(|w| w.0 > now).min())
            .or_else(|| intervals.iter().max());
        if let Some(w) = selected {
            pair(out, "Scene", id, *w)
        }
    }
}
fn stage(
    meta: &Metadata,
    plan: &Plan,
    theme: u32,
    w: Interval,
    activities: &mut Windows,
    out: &mut Dates,
) {
    let theme = if theme == 2 { 25 } else { theme };
    let theme = *meta.theme_alias.get(&theme).unwrap_or(&theme);
    let selected: BTreeSet<_> = plan.activities.iter().copied().collect();
    for id in 3..=58 {
        pair(out, "Scene", id, if id == theme { w } else { OFF });
    }
    for id in 12000..=12003 {
        pair(
            out,
            "SeasonalMiniGames",
            id,
            if id == plan.arcade { w } else { OFF },
        );
    }
    if FESTIVALS.iter().any(|i| selected.contains(i)) {
        pair(out, "NPC", 10301, w);
    }
    if selected.contains(&KOI) {
        deadline(out, "ActivityJinli", KOI, w, Some(meta.koi_seconds));
    }
    let mut controlled = meta.controlled.clone();
    controlled.extend(&selected);
    if selected.iter().any(|i| meta.photo.contains_key(i)) {
        controlled.extend(meta.photo.keys());
        for (&id, &offset) in &meta.photo {
            if selected.contains(&id) {
                deadline(out, "ActivityFashionShow", id, w, offset);
            }
        }
    }
    if !selected.is_disjoint(&meta.passes) {
        controlled.extend(&meta.passes);
    }
    for id in controlled {
        activities.insert(id, if selected.contains(&id) { w } else { OFF });
    }
}

fn blessing_dates(
    meta: &Metadata,
    overrides: &[Blessing],
    now: i64,
    out: &mut Dates,
) -> Result<()> {
    // Edition 107 has placeholder dates from before the first playable edition.
    let mut editions = meta.blessings.stock.clone();
    editions.remove(&107);
    let mut dates = Series::new(editions).replay(now);
    for r in overrides {
        let stock = meta
            .blessings
            .stock
            .get(&r.id)
            .context("unknown blessing edition")?;
        dates.insert(
            r.id,
            if r.enabled {
                (
                    r.opens_at.as_ref().map_or(stock.0, |s| s.0),
                    r.closes_at.as_ref().map_or(stock.1, |s| s.0),
                )
            } else {
                OFF
            },
        );
    }
    for (id, w) in dates {
        pair(out, "BlessingTree", id, w);
    }
    Ok(())
}

pub(super) fn dates(meta: &Metadata, plan: &Value, now_utc: i64) -> Result<Dates> {
    let now = now_utc + 28800;
    let plan = Plan::deserialize(plan)?;
    let active = plan.theme.and_then(|theme| {
        let w = (plan.opens_at.as_ref()?.0, plan.closes_at.as_ref()?.0);
        (w.0 <= now && now <= w.1).then_some((theme, w))
    });
    let selected = if active.is_some() {
        plan.activities.as_slice()
    } else {
        &[]
    };
    let permanent = plan.activity_mode == "permanent";
    let mut out = Dates::new();
    let mut entrances = Windows::new();
    if permanent {
        let preferred: Vec<_> = selected
            .iter()
            .chain(&plan.preferred_events)
            .copied()
            .collect();
        let arcade = if !meta.national {
            0
        } else if active.is_some() {
            plan.arcade
        } else {
            meta.arcades.current(now)
        };
        entrances = permanent_entrances(&preferred, arcade, now)
            .into_iter()
            .map(|(id, on)| (id, if on { PERMANENT } else { OFF }))
            .collect();
    }
    if !meta.national {
        for id in &meta.steam_shared {
            if let Some(w) = entrances.get(id) {
                pair(&mut out, "Activity", *id, *w);
            }
        }
        return Ok(out);
    }
    let mut activities: Windows = meta
        .activity_series
        .values()
        .flat_map(|s| s.replay(now))
        .collect();
    let festival = FESTIVALS
        .iter()
        .filter_map(|id| activities.get(id))
        .find(|w| w.0 <= now && now <= w.1)
        .copied();
    if let Some((theme, w)) = active {
        stage(meta, &plan, theme, w, &mut activities, &mut out);
    } else {
        rotate_themes(meta, now, &mut out);
        for (id, w) in meta.arcades.replay(now) {
            pair(&mut out, "SeasonalMiniGames", id, w);
        }
    }
    if let Some(w) = festival.filter(|_| !FESTIVALS.iter().any(|i| selected.contains(i))) {
        pair(&mut out, "NPC", 10301, w);
    }
    if permanent {
        activities.extend(entrances);
        pair(&mut out, "NPC", 10301, PERMANENT);
        deadline(&mut out, "ActivityJinli", KOI, PERMANENT, None);
    }
    for &id in &meta.wheels {
        activities.insert(id, PERMANENT);
    }
    for (id, w) in activities {
        pair(&mut out, "Activity", id, w);
        if let Some(&shop) = meta.markets.get(&id) {
            pair(&mut out, "Shop", shop, w);
            pair(
                &mut out,
                "Offer",
                shop,
                (w.0 + i64::from(shop == 100100), w.1),
            );
        }
        if let Some(&offset) = meta.photo.get(&id) {
            if w != OFF && (permanent || !selected.contains(&id)) {
                deadline(&mut out, "ActivityFashionShow", id, w, offset);
            }
        }
    }
    blessing_dates(meta, &plan.blessings, now, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inclusive_replay_and_active_stage_across_leap_midnight() {
        let start = "2028-02-28 23:59:59";
        let end = "2028-02-29 00:00:00";
        let meta: Metadata = serde_json::from_value(json!({
            "national":true,"theme_alias":{"25":21},"activity_series":{},
            "themes":[[4,start,end]],"arcades":[],"blessings":[[107,start,end],[101,start,end]],
            "controlled":[],"passes":[3001],"photo":{"5002":0},"markets":{"3001":100100},
            "koi_seconds":0,"wheels":[],"steam_shared":[]
        }))
        .unwrap();
        let plan = json!({"theme":2,"arcade":12003,"opens_at":start,"closes_at":end,
            "activities":[3001,5002,KOI],"blessings":[{"id":107,"enabled":false,"opens_at":null,"closes_at":null}]});
        let at = parse(end).unwrap() - 28800;
        let last = dates(&meta, &plan, at).unwrap();
        let field = |name: &str, id| (name.to_owned(), id);
        assert_eq!(last[&field("Scene", 21)], [start, end]);
        assert_eq!(last[&field("Offer", 100100)], [end, end]);
        assert_eq!(last[&field("Shop", 100100)], [start, end]);
        assert_eq!(last[&field("ActivityFashionShow", 5002)], [start]);
        assert_eq!(last[&field("ActivityJinli", KOI)], [start]);
        assert_eq!(
            last[&field("BlessingTree", 107)],
            [format(OFF.0), format(OFF.1)]
        );
        assert!(!last.contains_key(&field("BlessingTree", 101)));
        let next = dates(&meta, &plan, at + 1).unwrap();
        assert!(!next.contains_key(&field("Shop", 100100)));
        assert_eq!(
            next[&field("Scene", 4)],
            ["2028-02-29 00:00:01", "2028-02-29 00:00:02"]
        );
        assert_eq!(next[&field("BlessingTree", 101)], next[&field("Scene", 4)]);
    }
}
