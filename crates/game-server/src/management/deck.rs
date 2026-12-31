//! Live arena controls. Only the audit survives a service restart.
use super::{
    actions,
    identity::{Authority, Principal},
    Fault,
};
use crate::{deck::Options, runtime::Runtime};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(super) const VIEW: &str = "deck.view";
pub(super) const MANAGE: &str = "deck.manage";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    instance: String,
    revision: u64,
    options: Options,
    confirm: String,
}

impl Edit {
    fn parse(v: &Value) -> Result<Self, Fault> {
        if !v.is_object() || !v["options"].is_object() {
            return Err(Fault::bad());
        }
        let edit: Self = serde_json::from_value(v.clone()).map_err(|_| Fault::bad())?;
        let options = edit.options;
        if !(1..=32).contains(&options.limit) || !(1..=2).contains(&options.area) {
            return Err(Fault::bad());
        }
        let action = match options.mode {
            0 => "close",
            1 => "open",
            2 => "drain",
            _ => return Err(Fault::bad()),
        };
        if edit.confirm != action {
            return Err(Fault(400, "deck_confirm"));
        }
        Ok(edit)
    }
}

pub(super) struct Control {
    rt: Arc<Runtime>,
    instance: String,
    update: Mutex<()>,
}

impl Control {
    pub(super) fn new(rt: Arc<Runtime>) -> Self {
        Self {
            rt,
            // The arena revision starts at 1 on each launch. A stale browser
            // must never be able to close a new instance with the same revision.
            instance: hex::encode(rand::random::<[u8; 16]>()),
            update: Mutex::new(()),
        }
    }

    pub(super) fn view(&self) -> Value {
        let mut report = self.rt.deck.report();
        report["instance"] = json!(self.instance);
        report
    }

    pub(super) async fn edit(
        self: &Arc<Self>,
        db: &PgPool,
        authority: &Authority,
        actor: &Principal,
        value: &Value,
    ) -> Result<Value, Fault> {
        if !actor.can(VIEW) || !actor.can(MANAGE) {
            return Err(Fault(403, "forbidden"));
        }
        let edit = Edit::parse(value)?;
        let guard = authority.operation_guard(actor, MANAGE).await?;
        let (control, db, actor) = (self.clone(), db.clone(), actor.name.clone());
        // Serialize only administrative writes. Never hold the arena mutex over
        // database I/O. Finish the audit and handoff if the browser goes away.
        tokio::spawn(async move {
            let _guard = guard;
            let _serial = control.update.lock().await;
            let before = control.rt.deck.report();
            if edit.instance != control.instance || before["revision"] != edit.revision {
                return Err(Fault(409, "deck_changed"));
            }
            let detail = json!({
                "instance": edit.instance, "revision": edit.revision,
                "action": edit.confirm, "before": before["options"], "after": edit.options,
            });
            let mut tx = db.begin().await?;
            actions::audit(
                &mut tx,
                &actor,
                MANAGE,
                None,
                "changed",
                &detail.to_string(),
            )
            .await?;
            tx.commit().await?;
            if !control.rt.deck.configure(edit.revision, edit.options) {
                return Err(Fault(409, "deck_changed"));
            }
            Ok(control.view())
        })
        .await
        .map_err(|_| Fault(503, "storage_error"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_matching_action_and_bounded_arena_options() {
        let mut change = json!({
            "instance": "00112233445566778899aabbccddeeff", "revision": 1,
            "options": Options::default(), "confirm": "open"
        });
        for (mode, action) in [(0, "close"), (1, "open"), (2, "drain")] {
            change["options"]["mode"] = json!(mode);
            for word in ["close", "open", "drain", ""] {
                change["confirm"] = json!(word);
                assert_eq!(Edit::parse(&change).is_ok(), word == action);
            }
        }
        change["confirm"] = json!("drain");
        for (key, value) in [
            ("mode", 3),
            ("area", 0),
            ("area", 3),
            ("limit", 0),
            ("limit", 33),
            ("uid", 1),
        ] {
            let mut bad = change.clone();
            bad["options"][key] = json!(value);
            assert!(Edit::parse(&bad).is_err());
        }
        change["options"]["area"] = json!(2);
        change["options"]["limit"] = json!(32);
        assert!(Edit::parse(&change).is_ok());
        change["extra"] = json!(true);
        assert!(Edit::parse(&change).is_err());
    }
}
