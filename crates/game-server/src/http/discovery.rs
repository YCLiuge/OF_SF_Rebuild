//! Launcher discovery is loaded once. An advertised realm keeps its identity across restarts and cold migration.
use crate::accounts::REALM;
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use std::io::Read;
use std::{
    collections::HashSet,
    env,
    net::{IpAddr, Ipv6Addr},
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS public.of_native_realm_id (
    singleton boolean PRIMARY KEY CHECK (singleton), value bytea NOT NULL CHECK(octet_length(value)=16))";

fn hostname(raw: &str) -> Result<String> {
    if let Ok(ip) = raw.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    ensure!(
        raw.len() <= 253
            && raw.split('.').all(|label| !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')),
        "invalid advertised hostname"
    );
    Ok(raw.to_ascii_lowercase())
}

fn port(raw: &str) -> Result<u16> {
    ensure!(
        (1..=5).contains(&raw.len()) && raw.bytes().all(|c| c.is_ascii_digit()),
        "invalid advertised port"
    );
    let value: u16 = raw.parse()?;
    ensure!(value != 0, "invalid advertised port");
    Ok(value)
}

fn origin(raw: &str) -> Result<String> {
    let (scheme, tail) = raw.split_once("://").context("expected HTTPS origin")?;
    ensure!(
        scheme.eq_ignore_ascii_case("https") && raw.len() <= 270,
        "expected HTTPS origin"
    );
    let authority = tail.strip_suffix('/').unwrap_or(tail);
    let (host, suffix) = if let Some(ip) = authority.strip_prefix('[') {
        let (ip, suffix) = ip.split_once(']').context("unterminated IPv6 address")?;
        (format!("[{}]", ip.parse::<Ipv6Addr>()?), suffix)
    } else {
        let split = authority.find(':').unwrap_or(authority.len());
        (hostname(&authority[..split])?, &authority[split..])
    };
    let n = if suffix.is_empty() {
        443
    } else {
        port(suffix.strip_prefix(':').context("invalid HTTPS origin")?)?
    };
    Ok(format!("https://{host}:{n}"))
}

fn lines<T: Eq + std::hash::Hash + Clone>(
    raw: &str,
    parse: impl Fn(&str) -> Result<T>,
) -> Result<Vec<T>> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut unique = HashSet::new();
    let mut values = Vec::new();
    for entry in raw.split(',') {
        let value = parse(entry.trim())?;
        ensure!(
            values.len() < 8 && unique.insert(value.clone()),
            "expected up to eight distinct advertised lines"
        );
        values.push(value);
    }
    Ok(values)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModContent {
    origin: String,
    realm: String,
    channel: String,
    public_key: String,
    #[serde(default)]
    same_origin: bool,
    module: Option<String>,
}

/// Only these public fields are advertised. The operator config is read once at startup.
fn mod_content(reader: impl Read) -> Result<Value> {
    let mut bytes = Vec::new();
    reader.take(8193).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 8192, "content discovery exceeds 8 KiB");
    let config: ModContent = serde_json::from_slice(&bytes)?;
    for name in [&config.realm, &config.channel].into_iter().chain(config.module.iter()) {
        ensure!(
            !name.is_empty() && name.len() <= 128 && name != "." && name != ".."
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
            "invalid public content path segment"
        );
    }
    let key = hex::decode(config.public_key)?;
    ensure!(key.len() == 65 && key[0] == 4, "expected an uncompressed P-256 public key");
    let origin = origin(&config.origin)?;
    let mut public = json!({
        "origin": origin,
        "realm": config.realm,
        "channel": config.channel,
        "publicKey": hex::encode(key)
    });
    if config.same_origin {
        public["sameOrigin"] = true.into();
    }
    if let Some(module) = config.module {
        public["module"] = module.into();
        if config.same_origin {
            public["sessionSameOrigin"] = true.into();
        } else {
            public["sessionUrl"] = format!("wss://{}/mod/v1/session", &origin["https://".len()..]).into();
        }
    }
    Ok(public)
}

pub(super) struct Discovery {
    pub document: Value,
    hosts: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Value {
        json!({
            "realm":"ofsf", "channel":"stable", "origin":"https://MOD.example/",
            "publicKey":format!("04{}", "ac".repeat(64)), "operatorNote":"private"
        })
    }

    #[test]
    fn only_public_content_fields_enter_discovery() {
        let raw = config();
        let public = mod_content(raw.to_string().as_bytes()).unwrap();
        assert_eq!(public["origin"], "https://mod.example:443");
        assert_eq!(public["publicKey"], raw["publicKey"]);
        assert_eq!(public.as_object().unwrap().len(), 4);
        assert!(public.get("operatorNote").is_none());
    }

    #[test]
    fn rejects_incoherent_optional_content_config() {
        for (key, value) in [
            ("realm", ".."),
            ("channel", "stable/next"),
            ("origin", "https://example.com/admin"),
            ("origin", "http://example.com"),
            ("publicKey", "04abcdef"),
        ] {
            let mut raw = config();
            raw[key] = value.into();
            assert!(mod_content(raw.to_string().as_bytes()).is_err());
        }
        assert!(mod_content(vec![b' '; 8193].as_slice()).is_err());
    }

    #[test]
    fn multi_line_players_can_reuse_the_verified_realm_for_both_transports() {
        let mut raw = config();
        raw["sameOrigin"] = true.into();
        raw["module"] = "logic_main".into();
        let public = mod_content(raw.to_string().as_bytes()).unwrap();
        assert_eq!(public["module"], "logic_main");
        assert_eq!(public["sameOrigin"], true);
        assert_eq!(public["sessionSameOrigin"], true);
        assert!(public.get("sessionUrl").is_none());
        raw["sameOrigin"] = false.into();
        let independent = mod_content(raw.to_string().as_bytes()).unwrap();
        assert_eq!(independent["sessionUrl"], "wss://mod.example:443/mod/v1/session");
    }
}

impl Discovery {
    pub fn accepts(&self, host: &str) -> bool {
        self.hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host.trim_matches(['[', ']'])))
    }

    pub async fn open(pool: &PgPool, game_port: u16) -> Result<Self> {
        let host = hostname(&env::var("OF_GAME_HOST").unwrap_or_else(|_| "127.0.0.1".into()))?;
        ensure!(
            !matches!(host.as_str(), "0.0.0.0" | "::"),
            "advertise a reachable game host"
        );
        let mut hosts = env::var("OF_HTTP_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(hostname)
            .collect::<Result<Vec<_>>>()?;
        hosts.push(host.clone());
        let ports = lines(
            &env::var("OF_PLAYER_PUBLIC_PORTS").unwrap_or_default(),
            port,
        )?;
        let endpoints = lines(
            &env::var("OF_PLAYER_PUBLIC_ENDPOINTS").unwrap_or_default(),
            origin,
        )?;
        ensure!(
            ports.is_empty() || endpoints.is_empty(),
            "configure public ports or public endpoints for this realm"
        );
        let mut document = json!({"realm":REALM,"game_host":host,"game_port":game_port,
            "game_protocol":"overfield-packethead-protobuf","client_version":"1.1.12",
            "account_features":["captcha_lookup_v1","password_change_v1","first_launch_wait_v1","nickname_check_v1"],
            "save_import_features":["pets","field_progress","public_uid_label","fishing_rods","profile_sign","badge_tree","profile_birthday","achievement_history","map_achievement_history","home_furniture","appearance_selection"]});
        if let Some(path) = env::var_os("OFSF_MOD_CONTENT_CONFIG") {
            match std::fs::File::open(path).map_err(anyhow::Error::from).and_then(mod_content) {
                Ok(public) => document["modContent"] = public,
                Err(error) => eprintln!("Optional Mod content discovery disabled: {error}"),
            }
        }
        if !ports.is_empty() || !endpoints.is_empty() {
            let mut tx = pool.begin().await?;
            let fresh: [u8; 16] = rand::random();
            let id = stored_id(&mut tx, &fresh).await?;
            tx.commit().await?;
            document["realm_id"] = hex::encode(id).into();
            if !ports.is_empty() {
                document["public_ports"] = json!(ports);
            }
            if !endpoints.is_empty() {
                document["public_endpoints"] = json!(endpoints);
            }
        }
        Ok(Self { document, hosts })
    }
}

async fn stored_id(conn: &mut PgConnection, proposed: &[u8]) -> Result<Vec<u8>> {
    sqlx::query(SCHEMA).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO public.of_native_realm_id VALUES(true,$1) ON CONFLICT DO NOTHING")
        .bind(proposed)
        .execute(&mut *conn)
        .await?;
    Ok(
        sqlx::query_scalar("SELECT value FROM public.of_native_realm_id WHERE singleton")
            .fetch_one(conn)
            .await?,
    )
}

pub(crate) async fn restore(conn: &mut PgConnection, value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let id = hex::decode(
        value
            .as_str()
            .ok_or_else(|| anyhow!("invalid archived public realm ID"))?,
    )?;
    ensure!(id.len() == 16, "invalid archived public realm ID");
    ensure!(
        stored_id(conn, &id).await? == id,
        "archive belongs to another advertised realm identity"
    );
    Ok(())
}
