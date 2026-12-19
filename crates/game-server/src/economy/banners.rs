use super::{invalid, Tx};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use std::{
    collections::{BTreeMap as Map, BTreeSet as Set},
    sync::{Arc, RwLock},
};
type Groups = Map<u32, Vec<u32>>;
#[derive(Clone)]
pub(super) struct Banner {
    pub id: u32,
    pub ledger: i64,
    pub methods: [(i64, u32, i64); 2],
    pub pity: i32,
    pub sr: i32,
    pub cap: i64,
    pub weights: Vec<(u32, u32)>,
    pub guarantee: u32,
    pub pick: u32,
    pub threshold: i64,
    pub cards: Set<u32>,
}
pub(super) struct Editions {
    national: Map<u32, Banner>,
    steam: Map<u32, Banner>,
    early: Set<u32>,
    national_order: Vec<u32>,
    steam_order: Vec<u32>,
    pub tutorial: Banner,
    pub groups: Groups,
    pub steam_groups: Groups,
    pub choices: Groups,
    pub aliases: Map<u32, u32>,
    official: Set<u32>,
    steam_history: Map<u32, i64>,
    pub windows: [Map<u32, Map<u32, [Option<String>; 2]>>; 2],
}
static CATALOG: RwLock<Option<Arc<Editions>>> = RwLock::new(None);
pub(super) fn get() -> Result<Arc<Editions>, sqlx::Error> {
    CATALOG
        .read()
        .expect("banner catalog")
        .clone()
        .ok_or_else(|| invalid("banner catalog not loaded"))
}
pub(crate) fn prepare_recruit_policy(
    settings: Option<&str>,
    permanent: bool,
) -> Result<impl FnOnce() + Send, sqlx::Error> {
    let prepared = Arc::new(parse(&content()?, settings, permanent)?);
    Ok(move || *CATALOG.write().expect("banner catalog") = Some(prepared))
}
#[derive(Copy, Clone, PartialEq)]
pub(super) enum Edition {
    Old,
    Morning,
    National,
    SteamBase,
    SteamNew,
}
impl Edition {
    pub fn source(resource: &str, client: &str) -> Self {
        let date = resource.len() == 19
            && resource.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 4 | 7 | 10 | 13 | 16) {
                    c == b'-'
                } else {
                    c.is_ascii_digit()
                }
            });
        let year = if date {
            resource[..4].parse::<u16>().unwrap_or(0)
        } else {
            0
        };
        // The launcher uses a separate edition range when selected artwork omits restored roles.
        let year = if (6600..=8336).contains(&year) { year - 2000 } else { year };
        if resource == "2026-11-25-17-28-12" || (6200..=6336).contains(&year) {
            return Self::SteamNew;
        }
        if resource == "2026-10-24-12-00-58"
            || client == "2026-10-24-12-00-58"
            || (6000..=6136).contains(&year)
        {
            return Self::SteamBase;
        }
        if resource == "2026-11-25-10-44-03" || (4800..=4936).contains(&year) {
            return Self::Morning;
        }
        if matches!(resource, "2026-10-21-14-05-50" | "2026-11-07-22-39-35")
            || (4600..=4736).contains(&year)
        {
            return Self::Old;
        }
        Self::National
    }
    pub fn steam(self) -> bool {
        matches!(self, Self::SteamBase | Self::SteamNew)
    }
}
impl Editions {
    pub fn history_ledger(&self, e: Edition, wire: u32) -> Option<i64> {
        if e.steam() {
            return self
                .steam_history
                .get(&wire)
                .copied()
                .filter(|_| e != Edition::SteamBase || self.early.contains(&wire));
        }
        if self.official.contains(&wire) {
            Some(i64::from(wire))
        } else {
            self.aliases.get(&wire).map(|n| i64::from(*n))
        }
    }
    pub fn groups(&self, e: Edition) -> &Groups {
        if e.steam() {
            &self.steam_groups
        } else {
            &self.groups
        }
    }
    pub fn all(&self, e: Edition) -> impl Iterator<Item = &Banner> {
        let (order, table) = if e.steam() {
            (&self.steam_order, &self.steam)
        } else {
            (&self.national_order, &self.national)
        };
        order
            .iter()
            .filter_map(move |id| table.get(id))
            .filter(move |b| {
                let id = b.id;
                let expanded = matches!(id,5000..=5023|903000..=903023|905000..=905023);
                match e {
                    Edition::SteamBase => self.early.contains(&id),
                    Edition::Old => !expanded,
                    Edition::Morning => !expanded || (903000..=903023).contains(&id),
                    _ => true,
                }
            })
    }
    pub fn find(&self, e: Edition, wire: u32) -> Option<&Banner> {
        let id = if e.steam() {
            wire
        } else {
            *self.aliases.get(&wire).unwrap_or(&wire)
        };
        self.all(e).find(|b| b.id == id)
    }
}
fn content() -> Result<Value, sqlx::Error> {
    serde_json::from_str(include_str!("../../content/recruit-catalog.json"))
        .map_err(|_| invalid("invalid captured banner catalog"))
}
fn prog(v: &Value) -> Result<Vec<&Value>, sqlx::Error> {
    v.as_array()
        .map(|v| v.iter().collect())
        .ok_or_else(|| invalid("invalid banner list"))
}
fn number(v: &Value) -> Result<u32, sqlx::Error> {
    v.as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| invalid("invalid banner integer"))
}
#[derive(Deserialize)]
struct PosterSelection {
    banner: u32,
    group: u32,
    draws: i64,
}

#[derive(Deserialize)]
struct PosterRecruitment {
    groups: Groups,
    selection: PosterSelection,
}

impl PosterRecruitment {
    fn load() -> Result<Self, sqlx::Error> {
        serde_json::from_str(include_str!("../../content/recruit-posters.json"))
            .map_err(|_| invalid("invalid poster recruitment settings"))
    }

    fn extend(&self, groups: &mut Groups) {
        for (id, posters) in &self.groups {
            if let Some(members) = groups.get_mut(id) {
                for &poster in posters {
                    if !members.contains(&poster) {
                        members.push(poster);
                    }
                }
            }
        }
    }
}

fn parse(raw: &Value, policy: Option<&str>, permanent: bool) -> Result<Editions, sqlx::Error> {
    let mut rules = Map::new();
    let custom = policy
        .map(serde_json::from_str::<Value>)
        .transpose()
        .map_err(|_| invalid("invalid private recruitment policy JSON"))?;
    if custom.is_none() || permanent {
        for r in prog(&raw["defaults"]["pools"])? {
            rules.insert(number(&r["id"])?, r);
        }
    }
    if let Some(value) = &custom {
        let mut seen = Set::new();
        for r in prog(&value["pools"])? {
            let id = number(&r["id"])?;
            if !seen.insert(id) || raw["allowed"][id.to_string()].is_null() {
                return Err(invalid("unknown or duplicate configured banner"));
            }
            let pity = number(&r["pity"])?;
            let weights = r["weights"]
                .as_object()
                .ok_or_else(|| invalid("invalid configured probabilities"))?;
            let allowed: Vec<_> = prog(&raw["allowed"][id.to_string()])?
                .into_iter()
                .map(number)
                .collect::<Result<_, _>>()?;
            let mut total = 0_u32;
            for (k, v) in weights {
                let g = k.parse().map_err(|_| invalid("invalid configured group"))?;
                let w = number(v)?;
                if w > 10000 || !allowed.contains(&g) {
                    return Err(invalid("unexpected configured group or weight"));
                }
                total += w;
            }
            if !(1..=1000).contains(&pity) || total != 10000 || (id == 4000 && pity != 10) {
                return Err(invalid("invalid configured pity or weight sum"));
            }
            if let Some(sr) = r.get("sr_pity") {
                if id != 2000 || number(sr)? > 1000 {
                    return Err(invalid("invalid configured SR pity"));
                }
            }
            let enabled = r["enabled"]
                .as_bool()
                .ok_or_else(|| invalid("missing banner enabled flag"))?;
            if permanent || enabled {
                rules.insert(id, r);
            }
        }
    }
    let mut groups: Groups = serde_json::from_value(raw["groups"].clone())
        .map_err(|_| invalid("invalid national reward groups"))?;
    let mut steam_groups: Groups = serde_json::from_value(raw["steam_groups"].clone())
        .map_err(|_| invalid("invalid steam reward groups"))?;
    let posters = PosterRecruitment::load()?;
    posters.extend(&mut groups);
    posters.extend(&mut steam_groups);
    let build = |key: &str, groups: &Groups| -> Result<Map<u32, Banner>, sqlx::Error> {
        let mut out = Map::new();
        for r in prog(&raw[key])? {
            let id = number(&r["id"])?;
            let Some(policy) = rules.get(&number(&r["native"])?) else {
                continue;
            };
            let guarantee = number(&r["guarantee"])?;
            let native = number(&r["native_guarantee"])?;
            let mut weights = vec![];
            let mut cards = Set::new();
            for (name, v) in policy["weights"]
                .as_object()
                .ok_or_else(|| invalid("invalid banner weights"))?
            {
                let mut group = name.parse().map_err(|_| invalid("invalid banner group"))?;
                if group == native {
                    group = guarantee
                }
                let w = number(v)?;
                if w == 0 {
                    continue;
                }
                weights.push((group, w));
            }
            let mut referenced: Set<_> = weights.iter().map(|p| p.0).collect();
            if id != 4000 {
                referenced.insert(guarantee);
            }
            if id == 2000 {
                referenced.insert(300);
            }
            for gid in referenced {
                let members = groups
                    .get(&gid)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("unknown edition reward group"))?;
                cards.extend(members);
            }
            let method = |i: usize| -> Result<_, sqlx::Error> {
                let x = &r["methods"][i];
                Ok((
                    i64::from(number(&x[0])?),
                    number(&x[1])?,
                    i64::from(number(&x[2])?),
                ))
            };
            let (pick, threshold) = if key == "national" && id == posters.selection.banner {
                (posters.selection.group, posters.selection.draws)
            } else {
                (number(&r["pick"])?, i64::from(number(&r["threshold"])?))
            };
            out.insert(
                id,
                Banner {
                    id,
                    ledger: i64::from(number(&r["ledger"])?),
                    methods: [method(0)?, method(1)?],
                    pity: number(&policy["pity"])? as i32,
                    sr: if id == 2000 {
                        policy["sr_pity"].as_i64().unwrap_or(10) as i32
                    } else {
                        0
                    },
                    cap: i64::from(number(&r["cap"])?),
                    weights,
                    guarantee,
                    pick,
                    threshold,
                    cards,
                },
            );
        }
        Ok(out)
    };
    let map = |k: &str| {
        serde_json::from_value(raw[k].clone()).map_err(|_| invalid("invalid choice range"))
    };
    let defaults = &raw["defaults"]["pools"];
    let source = if permanent || custom.is_none() {
        defaults
    } else {
        &custom.as_ref().unwrap()["pools"]
    };
    let national_order = prog(source)?
        .into_iter()
        .map(|r| number(&r["id"]))
        .collect::<Result<_, _>>()?;
    let steam_order = prog(&raw["steam"])?
        .into_iter()
        .map(|r| number(&r["id"]))
        .collect::<Result<_, _>>()?;
    let tutorial = Banner {
        id: 2000,
        ledger: 2000,
        methods: [(1, 104, 1), (10, 104, 10)],
        pity: 70,
        sr: 10,
        cap: 0,
        weights: vec![],
        guarantee: 400,
        pick: 0,
        threshold: 0,
        cards: Set::from([102001]),
    };
    Ok(Editions {
        national_order,
        steam_order,
        tutorial,
        national: build("national", &groups)?,
        steam: build("steam", &steam_groups)?,
        early: serde_json::from_value(raw["steam_base"].clone())
            .map_err(|_| invalid("invalid steam catalog"))?,
        groups,
        steam_groups,
        choices: map("choices")?,
        aliases: serde_json::from_value(raw["aliases"].clone())
            .map_err(|_| invalid("invalid native banner aliases"))?,
        windows: serde_json::from_value(raw["fashion_windows"].clone())
            .map_err(|_| invalid("invalid fashion windows"))?,
        official: serde_json::from_value(raw["official"].clone())
            .map_err(|_| invalid("invalid native banner list"))?,
        steam_history: prog(&raw["steam"])?
            .into_iter()
            .map(|r| Ok((number(&r["id"])?, i64::from(number(&r["ledger"])?))))
            .collect::<Result<_, sqlx::Error>>()?,
    })
}
pub async fn import_recruit_policy(
    tx: &mut Tx<'_>,
    settings: Option<&str>,
    permanent: bool,
) -> Result<(), sqlx::Error> {
    parse(&content()?, settings, permanent)?;
    let existing: Option<(Option<String>, bool)> =
        sqlx::query_as("SELECT settings,permanent FROM of_native_econ_policy WHERE single")
            .fetch_optional(&mut **tx)
            .await?;
    if let Some((old, mode)) = existing {
        if old.as_deref() != settings || mode != permanent {
            return Err(invalid(
                "different owner recruitment settings already imported",
            ));
        }
        return Ok(());
    }
    sqlx::query("INSERT INTO of_native_econ_policy VALUES(true,$1,$2)")
        .bind(settings)
        .bind(permanent)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
pub(super) async fn load(db: &PgPool) -> Result<(), sqlx::Error> {
    let settings: Option<(Option<String>, bool)> =
        sqlx::query_as("SELECT settings,permanent FROM of_native_econ_policy WHERE single")
            .fetch_optional(db)
            .await?;
    let (value, mode) = settings.unwrap_or_default();
    prepare_recruit_policy(value.as_deref(), mode)?();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poster_rewards_keep_weights_ledgers_and_character_selection() {
        let raw = content().unwrap();
        let catalog = parse(&raw, None, false).unwrap();
        for edition in [Edition::Old, Edition::Morning, Edition::National, Edition::SteamBase, Edition::SteamNew] {
            let permanent = catalog.find(edition, 2000).unwrap();
            assert_eq!(permanent.ledger, 2000);
            assert_eq!(permanent.pick, 500);
            assert_eq!(permanent.threshold, 300);
            assert_eq!(permanent.weights, [(100, 9220), (200, 80), (300, 600), (400, 100)]);
            let group = catalog.groups(edition);
            assert_eq!(group[&100].iter().filter(|&&id| id == 10290).count(), 1);
            assert!(group[&200].contains(&10690) && group[&200].contains(&12040));
            assert!(!group[&500].contains(&10690) && !group[&500].contains(&12040));
        }
        let image_pool = catalog.find(Edition::National, 2002).unwrap();
        assert_eq!((image_pool.ledger, image_pool.pick, image_pool.threshold), (2002, 210, 300));
        assert!(catalog.groups[&210].contains(&10690) && catalog.groups[&210].contains(&12040));
        assert!(catalog.find(Edition::SteamNew, 2002).is_none());
    }
}
