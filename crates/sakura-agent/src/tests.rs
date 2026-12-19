use super::{agent::Agent, provider::*};
use anyhow::{bail, Result};
use of_line_control::{now, Change, Command, Edit, Mailbox, Outcome};
use serde_json::{json, Value};
use std::{cell::RefCell, fs, rc::Rc};

fn allowed() -> Value {
    json!({"name":"Player","type":"tcp","id":1,"node":3,"local_ip":"127.0.0.1",
        "local_port":7000,"remote":"8000","note":"一线","status":0,"online":true,
        "extra":"hidden","export":"hidden"})
}

fn policy() -> Policy {
    Policy {
        routes: vec![Route {
            id: 1,
            name: "Player".into(),
            label: "玩家一".into(),
            node: 3,
            remote: 8000,
            local: 7000,
        }],
    }
}

#[test]
fn does_not_leak_non_game_routes_or_credentials() {
    let policy = policy();
    let mut other = allowed();
    other["id"] = 2.into();
    other["note"] = "private".into();
    let result = select(&policy.routes, &json!([allowed(), other])).unwrap();
    assert_eq!(result.len(), 1);
    let public = serde_json::to_string(&result).unwrap();
    for key in ["private", "hidden", "local_port", "local_ip", "extra"] {
        assert!(!public.contains(key));
    }
    for (field, val) in [
        ("id", json!(2)),
        ("name", json!("other")),
        ("type", json!("http")),
        ("node", json!(7)),
        ("local_ip", json!("10.1.1.1")),
        ("local_port", json!(7001)),
        ("remote", json!("8001")),
    ] {
        let mut row = allowed();
        row[field] = val;
        assert!(select(&policy.routes, &json!([row])).unwrap().is_empty());
    }
    assert!(select(&policy.routes, &json!([allowed(), allowed()]))
        .unwrap()
        .is_empty());
    let mut config = crate::tests::policy();
    config.routes.push(config.routes[0].clone());
    assert!(config.validate().is_err());
}

#[test]
fn projects_only_measured_aggregates_and_orders_history() {
    assert_eq!(
        totals(&json!({"traffic":[0,"-11"],"sign":"private"})),
        Some((0, -11))
    );
    assert_eq!(
        history(&json!([["12-16", "7", 100], ["12-17", 4, 96]])),
        Some(vec![("12-16".into(), 7), ("12-17".into(), 4)])
    );
    assert!(history(&json!([["Bad day", 1, 0]])).is_none());
    assert_eq!(
        traffic(&json!({"1728000":12,"1724400":"18","777":123}), 1728000),
        Some(vec![(1724400, 18), (1728000, 12)])
    );
    assert!(traffic(&json!([]), 100).is_none());
    let (path, body) = Call::SetNote(42, "一线").request();
    assert_eq!(path, "/v4/tunnel/edit");
    assert_eq!(
        serde_json::from_slice::<Value>(&body.unwrap()).unwrap(),
        json!({"id":42,"note":"一线"})
    );
    assert_eq!(
        Call::Traffic(42).request(),
        ("/v4/tunnel/traffic?id=42".into(), None)
    );
}

struct Mock {
    row: Value,
    writes: usize,
    down: bool,
}
impl Api for Rc<RefCell<Mock>> {
    fn call(&mut self, call: Call<'_>) -> Result<Value> {
        let mut m = self.borrow_mut();
        if m.down {
            bail!("unavailable")
        }
        match call {
            Call::Account => Ok(json!({"traffic":[10,200]})),
            Call::History => Ok(json!([["12-16", 93, 210]])),
            Call::Traffic(1) => Ok(json!({now().to_string():42})),
            Call::Traffic(_) => panic!("unexpected traffic request"),
            Call::Tunnels => Ok(json!([m.row])),
            Call::SetNote(id, note) => {
                assert_eq!(id, 1);
                m.writes += 1;
                m.row["note"] = json!(note);
                bail!("lost acknowledgement")
            }
        }
    }
}

#[test]
fn edit_uses_fresh_authority_and_atomic_receipt() {
    let dir = std::env::temp_dir().join(format!("of-sakura-test-{}-{}", std::process::id(), now()));
    fs::create_dir(&dir).unwrap();
    for sub in ["runtime", "inbox"] {
        fs::create_dir(dir.join(sub)).unwrap();
    }
    let files = Mailbox::open(&dir).unwrap();
    let api = Rc::new(RefCell::new(Mock {
        row: allowed(),
        writes: 0,
        down: false,
    }));
    let mut worker = Agent::open(files.clone(), policy(), api.clone()).unwrap();
    worker.refresh().unwrap();
    for i in 0..3 {
        worker.sample(i).unwrap();
    }
    assert_eq!(worker.report.account.as_ref().unwrap().daily.len(), 1);
    assert_eq!(worker.report.lines[0].traffic[0].1, 42);
    let mut cmd = Command {
        request: 10,
        issued_at: now(),
        change: Change {
            id: 1,
            expected_revision: worker.report.lines[0].revision.clone(),
            edit: Edit::Note {
                note: "更新".into(),
            },
        },
    };
    let run = |a: &mut Agent<_>, c: &Command| {
        files.send(c).unwrap();
        a.serve_command().unwrap();
        files.report().unwrap().receipt.unwrap().outcome
    };
    assert_eq!(run(&mut worker, &cmd), Outcome::Stored);
    assert_eq!(run(&mut worker, &cmd), Outcome::Stored);
    cmd.request += 1;
    assert_eq!(run(&mut worker, &cmd), Outcome::Conflict);
    cmd.change.expected_revision = worker.report.lines[0].revision.clone();
    cmd.request += 1;
    cmd.change.edit = Edit::Maintenance { maintenance: true };
    assert_eq!(run(&mut worker, &cmd), Outcome::Stored);
    assert_eq!(api.borrow().writes, 1);
    let mut worker = Agent::open(files.clone(), policy(), api.clone()).unwrap();
    worker.refresh().unwrap();
    assert!(worker.report.lines[0].maintenance);
    assert!(worker.report.lines[0].online);
    cmd.request += 1;
    cmd.change.edit = Edit::Note {
        note: "stale".into(),
    };
    cmd.change.expected_revision = worker.report.lines[0].revision.clone();
    api.borrow_mut().down = true;
    assert_eq!(run(&mut worker, &cmd), Outcome::Unavailable);
    assert!(!worker.report.fresh(now()));
    api.borrow_mut().down = false;
    api.borrow_mut().row["local_port"] = 123.into();
    cmd.request += 1;
    assert_eq!(run(&mut worker, &cmd), Outcome::Conflict);
    assert!(worker.report.lines.is_empty());
    cmd.request += 1;
    cmd.issued_at = 1;
    assert_eq!(run(&mut worker, &cmd), Outcome::Expired);
    assert_eq!(api.borrow().writes, 1);
    fs::remove_dir_all(dir).unwrap();
}
