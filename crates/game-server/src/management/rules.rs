use super::{actions, configuration, Fault};
use anyhow::{ensure, Context};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    sync::{LazyLock, OnceLock},
};

const MAX_FURNITURE_POINTS: u32 = i32::MAX as u32;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rules {
    pub public_min: u32,
    pub public_max: u32,
    pub uid_start: u32,
    pub home_furniture_limit: u32,
    /// Base points for a private home. Zero preserves the game's configured base.
    #[serde(default)]
    pub home_furniture_point_limit: u32,
    pub visitor_furniture_limit: u32,
    pub public_furniture_limit: u32,
    pub public_furniture_scope: String,
    #[serde(default)]
    pub public_furniture_point_limit: u32,
    #[serde(default)]
    pub public_furniture_point_overrides: BTreeMap<u32, BTreeMap<u32, u32>>,
    pub world_min: u32,
    pub world_max: u32,
    pub mp_team_members: u32,
    pub mp_team_name_length: u32,
    pub mp_team_limit: u32,
    pub game_connections: u32,
    pub starter_teachable_actions: u32,
    pub fishing_min_level: u32,
    pub monster_gift_percent: u32,
    pub activity_fragment_percent: u32,
    pub activity_fragment_quantity: u32,
    pub ordinary_ground_drop_percent: u32,
    pub dungeon_star_reward_id: u32,
    pub enable_collapse_rooms: u32,
}
impl Default for Rules {
    fn default() -> Self {
        Self {
            public_min: 1,
            public_max: 99999,
            uid_start: 1000001,
            home_furniture_limit: 0,
            home_furniture_point_limit: 0,
            visitor_furniture_limit: 1,
            public_furniture_limit: 1,
            public_furniture_scope: "channel".into(),
            public_furniture_point_limit: 0,
            public_furniture_point_overrides: BTreeMap::new(),
            world_min: 1,
            world_max: 9999,
            mp_team_members: 16,
            mp_team_name_length: 20,
            mp_team_limit: 0,
            game_connections: 16384,
            starter_teachable_actions: 1,
            fishing_min_level: 1,
            monster_gift_percent: 20,
            activity_fragment_percent: 20,
            activity_fragment_quantity: 0,
            ordinary_ground_drop_percent: 20,
            dungeon_star_reward_id: 0,
            enable_collapse_rooms: 0,
        }
    }
}
impl Rules {
    pub(crate) fn home_furniture_budget(&self, catalog: u32, bonus: u32) -> u32 {
        let base = match self.home_furniture_point_limit {
            0 => catalog,
            value => value,
        };
        base.saturating_add(bonus).min(MAX_FURNITURE_POINTS)
    }

    pub(crate) fn public_furniture_budget(&self, (scene, channel): (u32, u32)) -> Option<u32> {
        if !crate::housing::furniture_scene(scene)
            || !(self.public_min..=self.public_max).contains(&channel)
        {
            return None;
        }
        let limit = self
            .public_furniture_point_overrides
            .get(&scene)
            .and_then(|room| room.get(&channel))
            .copied()
            .unwrap_or(self.public_furniture_point_limit);
        (limit != 0).then_some(limit)
    }
}
static CONFIG: OnceLock<Rules> = OnceLock::new();
static DEFAULT: LazyLock<Rules> = LazyLock::new(Rules::default);
pub(crate) fn active() -> &'static Rules {
    CONFIG.get().unwrap_or(&DEFAULT)
}
fn decode(raw: Option<String>) -> Result<Rules, Fault> {
    raw.map(|s| serde_json::from_str(&s).map_err(|_| Fault(503, "invalid_stored_rules")))
        .unwrap_or(Ok(Rules::default()))
}
pub(super) fn valid(r: &Rules) -> bool {
    (1..=1_000_000).contains(&r.game_connections)
        && r.ordinary_ground_drop_percent <= 100
        && r.activity_fragment_percent <= 100
        && r.monster_gift_percent <= 100
        && r.starter_teachable_actions <= 1
        && (1..=10).contains(&r.fishing_min_level)
        && r.enable_collapse_rooms <= 1
        && r.public_min > 0
        && r.public_min <= r.public_max
        && r.public_max < r.uid_start
        && r.world_min > 0
        && r.world_min <= r.world_max
        && (2..=16).contains(&r.mp_team_members)
        && (1..=20).contains(&r.mp_team_name_length)
        && matches!(r.public_furniture_scope.as_str(), "channel" | "realm")
        && r.home_furniture_point_limit <= MAX_FURNITURE_POINTS
        && r.public_furniture_point_limit <= MAX_FURNITURE_POINTS
        && r.public_furniture_point_overrides.iter().all(|(&scene, rooms)| {
            crate::housing::furniture_scene(scene)
                && rooms.iter().all(|(&channel, &points)| {
                    (r.public_min..=r.public_max).contains(&channel)
                        && points <= MAX_FURNITURE_POINTS
                })
        })
        && json!(r)
            .as_object()
            .unwrap()
            .values()
            .all(|v| v.as_u64().is_none_or(|n| n < u64::from(u32::MAX)))
}
pub(super) async fn read(db: &PgPool) -> Result<Value, Fault> {
    Ok(json!(decode(
        sqlx::query_scalar("SELECT settings FROM of_native_rules WHERE singleton")
            .fetch_optional(db)
            .await?
    )?))
}
pub(crate) async fn startup(db: &PgPool) -> anyhow::Result<()> {
    let v = read(db)
        .await
        .map_err(|_| anyhow::anyhow!("read stored gameplay rules"))?;
    let rules: Rules = serde_json::from_value(v)?;
    ensure!(valid(&rules), "invalid stored gameplay rules");
    CONFIG
        .set(rules)
        .map_err(|_| anyhow::anyhow!("gameplay rules already initialized"))?;
    Ok(())
}
pub(super) async fn change(
    tx: &mut Transaction<'_, Postgres>,
    actor: &str,
    op: &str,
    data: &Value,
    expected: Option<&str>,
) -> Result<Value, Fault> {
    let fields = data
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or(Fault::bad())?;
    let schema = &super::registry::get(op).ok_or(Fault::unknown())?.input["properties"];
    if fields.keys().any(|k| schema.get(k).is_none()) {
        return Err(Fault::bad());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(6177445119)")
        .execute(&mut **tx)
        .await?;
    let old = decode(
        sqlx::query_scalar("SELECT settings FROM of_native_rules WHERE singleton FOR UPDATE")
            .fetch_optional(&mut **tx)
            .await?,
    )?;
    let mut combined = json!(old);
    if expected.is_some_and(|token| token != configuration::revision(&combined)) {
        return Err(Fault(412, "config_changed"));
    }
    for (k, v) in fields {
        combined[k] = v.clone()
    }
    let updated: Rules = serde_json::from_value(combined.clone()).map_err(|_| Fault::bad())?;
    if !valid(&updated) {
        return Err(Fault::bad());
    }
    let combined = json!(updated);
    if updated.uid_start != old.uid_start {
        let issued: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_players)")
            .fetch_one(&mut **tx)
            .await?;
        if issued {
            return Err(Fault(409, "uids_already_issued"));
        }
        // ALTER SEQUENCE RESTART is transactional, unlike setval().
        let seq: String =
            sqlx::query_scalar("SELECT pg_get_serial_sequence('of_native_players','uid')")
                .fetch_one(&mut **tx)
                .await?;
        sqlx::query(&format!(
            "ALTER SEQUENCE {seq} RESTART WITH {}",
            updated.uid_start
        ))
        .execute(&mut **tx)
        .await?;
    }
    if fields.contains_key("game_connections") {
        sqlx::query("INSERT INTO of_native_capacity VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET lim=excluded.lim")
            .bind(updated.game_connections as i32).execute(&mut **tx).await?;
    }
    sqlx::query("INSERT INTO of_native_rules VALUES(true,$1) ON CONFLICT(singleton) DO UPDATE SET settings=excluded.settings")
        .bind(combined.to_string()).execute(&mut **tx).await?;
    actions::audit(tx, actor, op, None, "stored", &data.to_string()).await?;
    Ok(combined)
}
pub(super) async fn offline(path: &Path) -> anyhow::Result<()> {
    let mut raw = vec![];
    std::fs::File::open(path)?
        .take(32769)
        .read_to_end(&mut raw)?;
    ensure!(raw.len() <= 32768, "settings JSON too large");
    let data: Value = serde_json::from_slice(&raw)?;
    let dsn = std::env::var("OFSF_DATABASE_URL").context("set OFSF_DATABASE_URL")?;
    let mut db = PgConnection::connect(&dsn).await?;
    let mut tx = db.begin().await?;
    let lease: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(6177445104)")
        .fetch_one(&mut *tx)
        .await?;
    ensure!(lease, "stop the realm before changing its rules");
    let actor: String = sqlx::query_scalar("SELECT 'db:'||session_user")
        .fetch_one(&mut *tx)
        .await?;
    let result = change(&mut tx, &actor, "rules.set", &data, None)
        .await
        .map_err(|Fault(_, why)| anyhow::anyhow!("rules.set: {why}"))?;
    tx.commit().await?;
    println!(
        "{}",
        json!({"apiVersion":"overfield.admin/v1","ok":true,"result":result})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_rules_keep_catalog_home_capacity_and_unlimited_public_points() {
        let mut legacy = json!(Rules::default());
        let fields = legacy.as_object_mut().unwrap();
        fields.remove("home_furniture_point_limit");
        fields.remove("public_furniture_point_limit");
        fields.remove("public_furniture_point_overrides");
        let native = decode(Some(legacy.to_string())).unwrap();
        assert!(valid(&native));
        assert_eq!(native.home_furniture_budget(200_000, 10_000), 210_000);
        assert_eq!(native.public_furniture_limit, 1);
        assert_eq!(native.public_furniture_budget((9999, 1)), None);
    }

    #[test]
    fn private_base_is_independent_and_bonus_cannot_overflow() {
        let mut settings = Rules {
            home_furniture_point_limit: 1_000_000,
            public_furniture_point_limit: 9000,
            ..Rules::default()
        };
        assert!(valid(&settings));
        assert_eq!(settings.home_furniture_budget(200_000, 10_000), 1_010_000);
        assert_eq!(settings.public_furniture_budget((9999, 1)), Some(9000));
        settings.home_furniture_point_limit = MAX_FURNITURE_POINTS;
        assert!(valid(&settings));
        assert_eq!(settings.home_furniture_budget(1, 10_000), MAX_FURNITURE_POINTS);
        settings.home_furniture_point_limit += 1;
        assert!(!valid(&settings));
    }

    #[test]
    fn public_point_overrides_are_scoped_to_map_and_channel() {
        let mut settings = Rules {
            public_furniture_point_limit: 9000,
            public_furniture_point_overrides: [
                (9999, [(1, 4800), (2, 0)].into()),
                (1000, [(1, 2595)].into()),
            ]
            .into(),
            ..Rules::default()
        };
        assert!(valid(&settings));
        assert_eq!(settings.public_furniture_budget((9999, 1)), Some(4800));
        assert_eq!(settings.public_furniture_budget((9999, 2)), None);
        assert_eq!(settings.public_furniture_budget((9999, 3)), Some(9000));
        assert_eq!(settings.public_furniture_budget((1000, 1)), Some(2595));
        assert_eq!(settings.public_furniture_budget((9999, 1_000_001)), None);
        assert_eq!(settings.public_furniture_budget((100, 1)), None);
        settings
            .public_furniture_point_overrides
            .get_mut(&1000)
            .unwrap()
            .insert(1_000_001, 100);
        assert!(!valid(&settings));
    }
}
