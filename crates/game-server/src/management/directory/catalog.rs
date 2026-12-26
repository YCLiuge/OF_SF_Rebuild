//! One immutable index for the reference catalogue and all three grant pickers.
use super::{actions, lookup, Fault, Reward, RewardUse, REWARDS};
use crate::{accounts::case_fold, economy};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::LazyLock};

const PAGE: usize = 24;

#[derive(Deserialize)]
struct Details {
    sections: Vec<(String, Vec<String>)>,
    // System and quality distinguish different templates with the same name.
    equipment: BTreeMap<u32, (u8, u8)>,
}

#[derive(Default)]
struct Channel {
    all: Vec<usize>,
    groups: BTreeMap<&'static str, Vec<usize>>,
}

impl Channel {
    fn add(&mut self, index: usize, group: &'static str) {
        self.all.push(index);
        self.groups.entry(group).or_default().push(index);
    }

    fn rows(&self, group: &str) -> &[usize] {
        if group.is_empty() {
            &self.all
        } else {
            self.groups
                .get(group)
                .map(Vec::as_slice)
                .unwrap_or_default()
        }
    }
}

struct Index {
    all: Channel,
    mail: Channel,
    codes: Channel,
    names: Vec<String>,
    details: Details,
}

static INDEX: LazyLock<Index> = LazyLock::new(|| {
    let mut index = Index {
        all: Channel::default(),
        mail: Channel::default(),
        codes: Channel::default(),
        names: Vec::with_capacity(REWARDS.len()),
        details: serde_json::from_str(include_str!("../../../content/manager-reward-details.json"))
            .expect("invalid bundled reward groups"),
    };
    for (i, (_, name, group, mail_max, code_max)) in REWARDS.iter().enumerate() {
        index.names.push(case_fold(name.chars()));
        index.all.add(i, group);
        if *mail_max != 0 {
            index.mail.add(i, group);
        }
        if *code_max != 0 {
            index.codes.add(i, group);
        }
    }
    // Never silently label a different set as the one granted by the weapon bundle.
    assert!(
        index
            .all
            .rows("武器")
            .iter()
            .map(|&i| REWARDS[i].0)
            .eq(economy::weapon_set::ids().iter().copied()),
        "stale bundled weapon catalogue"
    );
    index
});

fn item(row: &Reward, usage: Option<RewardUse>) -> Value {
    let mut view = json!({"id":row.0, "name":row.1, "group":row.2,
        "maximum":usage.map_or(0, |kind| kind.maximum(row))});
    if usage.is_none() {
        // A reference lookup does not grant eligibility. A draft uses its own limit.
        view["limits"] = json!({
            "mail":RewardUse::Mail.maximum(row),
            "inventory":RewardUse::Inventory.maximum(row),
            "codes":RewardUse::Code.maximum(row),
        });
    }
    view
}

pub(super) fn search(v: &Value) -> Result<Value, Fault> {
    actions::only(v, &["channel", "group", "query", "offset", "bulk"])?;
    let bulk = v
        .get("bulk")
        .map_or(Some(false), Value::as_bool)
        .ok_or(Fault::bad())?;
    let index = &*INDEX;
    let (channel, usage) = match actions::text(v, "channel", 10)? {
        "all" => (&index.all, None),
        "mail" => (&index.mail, Some(RewardUse::Mail)),
        // Inventory and mail use the same eligible IDs, with different bulk limits.
        "inventory" => (&index.mail, Some(RewardUse::Inventory)),
        "codes" => (&index.codes, Some(RewardUse::Code)),
        _ => return Err(Fault::bad()),
    };
    let raw = v["query"].as_str().unwrap_or("");
    // Keep the existing Python str.strip().casefold() behavior without NFKC.
    let trimmed =
        raw.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    let query = case_fold(trimmed.chars());
    let group = v["group"].as_str().unwrap_or("");
    let offset = v
        .get("offset")
        .map_or(Some(0), Value::as_i64)
        .filter(|n| (0..=1_000_000).contains(n))
        .ok_or(Fault::bad())? as usize;
    if bulk && (offset != 0 || !matches!(usage, Some(RewardUse::Mail | RewardUse::Code))) {
        return Err(Fault::bad());
    }
    if query.len() > 512 || group.len() > 128 {
        return Err(Fault::bad());
    }
    let rows = channel.rows(group);
    let limit = if bulk { rows.len() } else { PAGE };
    let mut page = Vec::with_capacity(limit);
    let total = if query.is_empty() {
        page.extend(rows.iter().skip(offset).take(limit).map(|&i| &REWARDS[i]));
        rows.len()
    } else if query.bytes().all(|b| b.is_ascii_digit()) {
        let row = query
            .parse::<u32>()
            .ok()
            .filter(|id| id.to_string() == query)
            .and_then(lookup)
            .filter(|r| {
                usage.is_none_or(|kind| kind.maximum(r) > 0) && (group.is_empty() || group == r.2)
            });
        if offset == 0 {
            page.extend(row);
        }
        usize::from(row.is_some())
    } else {
        let mut matches = 0;
        for &i in rows {
            if index.names[i].contains(&query) {
                if matches >= offset && page.len() < limit {
                    page.push(&REWARDS[i]);
                }
                matches += 1;
            }
        }
        matches
    };
    let groups: Vec<_> = channel.groups.keys().collect();
    let sections: Vec<_> = index
        .details
        .sections
        .iter()
        .filter_map(|(section, names)| {
            let entries: Vec<_> = names
                .iter()
                .filter_map(|name| {
                    channel
                        .groups
                        .get(name.as_str())
                        .map(|rows| (name, rows.len()))
                })
                .collect();
            (!entries.is_empty()).then_some((section, entries))
        })
        .collect();
    let items: Vec<_> = page.iter().map(|row| item(row, usage)).collect();
    let equipment: BTreeMap<_, _> = page
        .iter()
        .filter_map(|row| index.details.equipment.get_key_value(&row.0))
        .collect();
    Ok(
        json!({"items":items, "groups":groups, "sections":sections, "equipment":equipment,
        "total":total, "page_size":if bulk { total } else { PAGE }}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn read(channel: &str, group: &str, query: &str, offset: usize) -> Value {
        search(&json!({"channel":channel,"group":group,"query":query,"offset":offset}))
            .ok()
            .unwrap()
    }

    #[test]
    fn each_channel_is_a_partition_with_no_lost_items() {
        for (channel, expected) in [
            ("all", 11483),
            ("mail", 11351),
            ("inventory", 11351),
            ("codes", 11015),
        ] {
            let first = read(channel, "", "", 0);
            assert_eq!(first["total"], expected);
            let mut ids = BTreeSet::new();
            let mut groups = BTreeSet::new();
            for section in first["sections"].as_array().unwrap() {
                for entry in section[1].as_array().unwrap() {
                    let group = entry[0].as_str().unwrap();
                    assert!(groups.insert(group));
                    let size = entry[1].as_u64().unwrap() as usize;
                    for offset in (0..size).step_by(PAGE) {
                        let page = read(channel, group, "", offset);
                        assert_eq!(page["total"], size);
                        let items = page["items"].as_array().unwrap();
                        assert_eq!(items.len(), PAGE.min(size - offset));
                        for item in items {
                            assert_eq!(item["group"], group);
                            assert!(ids.insert(item["id"].as_u64().unwrap()));
                            assert_eq!(item["maximum"] == 0, channel == "all");
                        }
                    }
                }
            }
            assert_eq!(ids.len(), expected);
            assert_eq!(first["groups"], json!(groups));
        }
    }

    #[test]
    fn bulk_selection_obeys_channel_group_and_query() {
        for (channel, expected) in [("mail", 11351), ("codes", 11015)] {
            let result = search(&json!({"channel":channel, "bulk":true}))
                .ok()
                .unwrap();
            assert_eq!(result["items"].as_array().unwrap().len(), expected);
            assert!(result["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["maximum"] != 0));
            for id in [11150, 1201100] {
                assert_eq!(read(channel, "", &id.to_string(), 0)["total"], 0);
            }
            let weapons = search(&json!({"channel":channel,"bulk":true,"group":"武器"}))
                .ok()
                .unwrap();
            assert_eq!(weapons["items"].as_array().unwrap().len(), 444);
            let filtered =
                search(&json!({"channel":channel,"bulk":true,"group":"武器","query":"101"}))
                    .ok()
                    .unwrap();
            assert_eq!(filtered["total"], 0);
            assert!(search(&json!({"channel":channel,"bulk":true,"offset":24})).is_err());
        }
        for channel in ["inventory", "all"] {
            assert!(search(&json!({"channel":channel,"bulk":true})).is_err());
        }
    }

    #[test]
    fn weapons_match_the_grant_set_in_all_views() {
        for channel in ["all", "mail", "inventory", "codes"] {
            let mut ids = Vec::new();
            for offset in (0..444).step_by(PAGE) {
                let page = read(channel, "武器", "", offset);
                assert_eq!(page["total"], 444);
                for item in page["items"].as_array().unwrap() {
                    let id = item["id"].as_u64().unwrap() as u32;
                    ids.push(id);
                    let gear = &page["equipment"][id.to_string()];
                    assert!(matches!(gear[0].as_u64(), Some(1..=4)));
                    assert!(matches!(gear[1].as_u64(), Some(0..=4)));
                }
            }
            assert_eq!(ids, economy::weapon_set::ids());
            for id in [205, 601, 611, 1000001, 1001001, 1302108, 2111001, 3101001] {
                assert_eq!(read(channel, "武器", &id.to_string(), 0)["total"], 0);
            }
        }
    }

    #[test]
    fn reference_search_and_channel_limits() {
        for (id, label) in [
            ("205", "强化材料"),
            ("611", "模块展示占位"),
            ("1001001", "生活工具"),
            ("2111001", "装备模块"),
            ("3101001", "技能卡"),
            ("1302108", "其他武器模板"),
        ] {
            assert_eq!(read("all", "", id, 0)["items"][0]["group"], label);
        }
        let page = read("all", "", "　101 ", 0);
        assert_eq!(
            page["items"][0]["limits"],
            json!({"mail":u32::MAX, "inventory":1_000_000, "codes":1_000_000})
        );
        assert_eq!(
            read("all", "", "118", 0)["items"][0]["limits"],
            json!({"mail":0,"inventory":0,"codes":0})
        );
        assert_eq!(read("mail", "", "118", 0)["total"], 0);
        assert_eq!(
            read("inventory", "", "101", 0)["items"][0]["maximum"],
            1_000_000
        );
        assert_eq!(read("all", "", "00101", 0)["total"], 0);
        assert_eq!(read("all", "", "101", 1)["items"], json!([]));
        assert_eq!(read("mail", "武器", "未知模块", 0)["total"], 0);
        assert_eq!(read("mail", "不存在", "101", 0)["total"], 0);
        assert!(search(&json!({"channel":"unknown"})).is_err());
        assert!(search(&json!({"channel":"all","offset":-1})).is_err());
    }
}
