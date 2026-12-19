//! The provider surface is closed. Callers cannot supply a URL, method, header,
//! or arbitrary tunnel fields. Discard unrequested account properties here.
use anyhow::{ensure, Result};
use of_line_control::{Line, MAX_LINES};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub id: u32,
    pub name: String,
    pub node: u32,
    pub remote: u16,
    pub local: u16,
    pub label: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub routes: Vec<Route>,
}
impl Policy {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MAX_LINES).contains(&self.routes.len()),
            "invalid route count"
        );
        let mut seen = BTreeSet::new();
        for r in &self.routes {
            ensure!(
                r.id > 0
                    && r.node > 0
                    && r.local > 0
                    && r.remote > 0
                    && !r.name.is_empty()
                    && r.name.len() <= 128
                    && !r.label.is_empty()
                    && r.label.len() <= 96
                    && !r.label.chars().any(char::is_control)
                    && seen.insert(r.id),
                "invalid route"
            );
        }
        Ok(())
    }
}

pub enum Call<'a> {
    Tunnels,
    Account,
    History,
    Traffic(u32),
    SetNote(u32, &'a str),
}

impl Call<'_> {
    pub fn request(&self) -> (String, Option<Vec<u8>>) {
        match self {
            Self::Tunnels => ("/v4/tunnels".into(), None),
            Self::Account => ("/v4/user/info".into(), None),
            Self::History => ("/v4/user/traffic_history?type=day".into(), None),
            Self::Traffic(id) => (format!("/v4/tunnel/traffic?id={id}"), None),
            Self::SetNote(id, note) => (
                "/v4/tunnel/edit".into(),
                Some(json!({"id":id,"note":note}).to_string().into_bytes()),
            ),
        }
    }
}

pub trait Api {
    fn call(&mut self, call: Call<'_>) -> Result<Value>;
}

fn unsigned(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

pub fn select(routes: &[Route], rows: &Value) -> Result<Vec<Line>> {
    let rows = rows
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("expected routes"))?;
    let mut result = Vec::new();
    for r in routes {
        let mut candidates = rows
            .iter()
            .filter(|v| unsigned(&v["id"]) == Some(r.id.into()));
        let Some(v) = candidates.next() else { continue };
        if candidates.next().is_some()
            || v["name"] != r.name
            || v["type"] != "tcp"
            || unsigned(&v["node"]) != Some(r.node.into())
            || !matches!(
                v["local_ip"].as_str(),
                Some("127.0.0.1" | "localhost" | "::1")
            )
            || unsigned(&v["local_port"]) != Some(r.local.into())
            || unsigned(&v["remote"]) != Some(r.remote.into())
        {
            continue;
        }
        let Some(online) = v["online"].as_bool() else {
            continue;
        };
        let note = v["note"].as_str().unwrap_or_default();
        if note.len() > 1024 {
            continue;
        }
        let mut line = Line {
            id: r.id,
            name: r.name.clone(),
            label: r.label.clone(),
            node: r.node,
            port: r.remote,
            online,
            restricted: unsigned(&v["status"]) != Some(0),
            note: note.into(),
            maintenance: false,
            revision: String::new(),
            traffic_at: 0,
            traffic: vec![],
        };
        line.revision = line.revision(r.local);
        result.push(line);
    }
    Ok(result)
}

pub fn totals(v: &Value) -> Option<(u64, i64)> {
    let t = &v["traffic"];
    Some((
        unsigned(&t[0])?,
        t[1].as_i64().or_else(|| t[1].as_str()?.parse().ok())?,
    ))
}

pub fn history(v: &Value) -> Option<Vec<(String, u64)>> {
    let rows = v.as_array()?;
    rows.iter()
        .rev()
        .take(7)
        .rev()
        .map(|row| {
            let day = row[0].as_str()?;
            if day.is_empty()
                || day.len() > 10
                || !day.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            {
                return None;
            }
            Some((day.into(), unsigned(&row[1])?))
        })
        .collect()
}

pub fn traffic(v: &Value, at: u64) -> Option<Vec<(u64, u64)>> {
    let mut points = BTreeMap::new();
    for (t, val) in v.as_object()? {
        let stamp = t.parse::<u64>().ok()?;
        if stamp >= at.saturating_sub(7 * 86400) && stamp <= at.saturating_add(300) {
            points.insert(stamp, unsigned(val)?);
        }
    }
    Some(points.into_iter().rev().take(168).rev().collect())
}
