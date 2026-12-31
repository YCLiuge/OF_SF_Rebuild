//! Operators manage sharing on approved routes. Only the owner can enroll
//! public destinations. File entries are never changed by a web request.
use super::{
    identity::{Authority, Principal},
    Fault,
};
use crate::scene::partners::{self, Control, Hub};
use of_partner_link::policy::{self, Address, Endpoint, Plan, Protocol};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;

pub(super) const VIEW: &str = "partners.view";
pub(super) const MANAGE: &str = "partners.manage";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    address: Address,
    #[serde(default)]
    prefix: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    add: Vec<Enrollment>,
    remove: Vec<String>,
}

impl Changes {
    fn prepare(
        &self,
        current: &partners::Config,
        pinned: usize,
        plan: &Plan,
    ) -> Result<Vec<Endpoint>, Fault> {
        let mut registry = current.registry.clone();
        if self.add.len() + self.remove.len() == 0
            || self.add.len() > policy::MAX_PARTNERS
            || self.remove.len() > policy::MAX_PARTNERS
        {
            return Err(Fault::bad());
        }
        for id in &self.remove {
            let index = registry
                .iter()
                .position(|r| &r.id == id)
                .ok_or(Fault(400, "partner_registry"))?;
            if index < pinned
                || current
                    .plan
                    .partners
                    .iter()
                    .any(|p| &p.id == id && p.enabled)
            {
                return Err(Fault(400, "partner_protected"));
            }
            registry.remove(index);
        }
        if registry.len() + self.add.len() > policy::MAX_PARTNERS {
            return Err(Fault(400, "partner_full"));
        }
        for item in &self.add {
            let id = partners::web_id(&item.address);
            if self.remove.contains(&id)
                || registry.iter().any(|e| {
                    e.addresses.contains(&item.address)
                        || e.id == id
                        || !item.prefix.is_empty() && e.prefix == item.prefix
                })
            {
                return Err(Fault(400, "partner_duplicate"));
            }
            let row = plan
                .partners
                .get(registry.len())
                .filter(|p| p.id == id && p.address == item.address)
                .ok_or(Fault(400, "partner_registry"))?;
            let endpoint = Endpoint {
                id,
                label: row.label.clone(),
                note: String::new(),
                protocol: Protocol::LinkV2,
                prefix: item.prefix.clone(),
                addresses: vec![item.address.clone()],
            };
            if !partners::valid_extra(&endpoint) || endpoint.prefix.len() > 64 {
                return Err(Fault(400, "partner_public"));
            }
            registry.push(endpoint);
        }
        Ok(registry)
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Save {
        revision: i64,
        plan: Plan,
        confirm: bool,
        #[serde(default)]
        directory: Option<Changes>,
    },
    Disconnect {},
}

pub(super) async fn edit(
    db: &PgPool,
    authority: &Authority,
    actor: &Principal,
    hub: &Hub,
    input: &Value,
) -> Result<Value, Fault> {
    if !actor.can(VIEW) || !actor.can(MANAGE) {
        return Err(Fault(403, "forbidden"));
    }
    let control = hub.controller().ok_or(Fault(409, "partner_unavailable"))?;
    let change: Edit = serde_json::from_value(input.clone()).map_err(|_| Fault::bad())?;
    let owner = actor.root;
    if matches!(
        change,
        Edit::Save {
            directory: Some(_),
            ..
        }
    ) && !owner
    {
        return Err(Fault(403, "forbidden"));
    }
    let guard = authority.operation_guard(actor, MANAGE).await?;
    let db = db.clone();
    let actor = actor.name.clone();
    // Finish the commit and the in-memory handoff even if the browser closes.
    tokio::spawn(async move {
        let _guard = guard;
        commit(&db, &actor, control, change, owner).await
    })
    .await
    .map_err(|_| Fault(503, "storage_error"))?
}
async fn commit(
    db: &PgPool,
    actor: &str,
    c: Arc<Control>,
    edit: Edit,
    owner: bool,
) -> Result<Value, Fault> {
    let _serial = c.update.lock().await;
    let mut next = c.snapshot();
    let mut directory_change = None;
    let (scene, world) = partners::bounds();
    let action = match edit {
        Edit::Save {
            revision,
            plan,
            confirm,
            directory,
        } => {
            if revision != next.revision {
                return Err(Fault(409, "partner_revision"));
            }
            if (plan.enabled || directory.is_some()) && !confirm {
                return Err(Fault(400, "partner_confirm"));
            }
            if let Some(changes) = directory {
                next.registry = changes.prepare(&next, c.base_count, &plan)?;
                directory_change = Some(changes);
            }
            plan.validate(&next.registry, scene, world)
                .map_err(|s| Fault(400, s))?;
            next.plan = plan;
            "save"
        }
        Edit::Disconnect {} => {
            next.plan.enabled = false;
            for p in &mut next.plan.partners {
                p.enabled = false
            }
            // Stop publication even if management storage is currently unavailable.
            c.apply(next.clone());
            "disconnect"
        }
    };
    let mut stored = next.plan.clone();
    stored.enabled = false;
    let detail = json!({"action":action,"enabled":next.plan.enabled,"from":next.revision,"directory":directory_change,
        "mesh":next.plan.mesh,"ignored":next.plan.ignored,
        "links":next.plan.partners.iter().map(|p|json!({"id":p.id,"enabled":p.enabled,"protocol":p.protocol,
        "room":p.presence,"nearby":p.nearby,"world":p.world,"rooms":p.rooms,"channels":p.channels,
        "limits":p.limits})).collect::<Vec<_>>()});
    let mut tx = db.begin().await?;
    let record: Option<(i64, i64)> = sqlx::query_as(
        "UPDATE of_native_partner_plan SET revision=revision+1,plan=$1,registry=$2,extra_routes=$5,
         changed_by=$3,changed_at=clock_timestamp() WHERE singleton AND revision=$4
         RETURNING revision,(extract(epoch from changed_at)*1000)::bigint",
    )
    .bind(serde_json::to_string(&stored).map_err(|_| Fault::bad())?)
    .bind(partners::registry_digest(&next.registry).map_err(|_| Fault::bad())?)
    .bind(actor)
    .bind(next.revision)
    .bind(serde_json::to_string(&next.registry[c.base_count..]).map_err(|_| Fault::bad())?)
    .fetch_optional(&mut *tx)
    .await?;
    let (revision, changed_at) = record.ok_or(Fault(409, "partner_revision"))?;
    sqlx::query("INSERT INTO of_native_management_audit(actor,operation,outcome,detail) VALUES($1,$2,'ok',$3)")
        .bind(actor).bind(MANAGE).bind(detail.to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    next.revision = revision;
    next.changed_by = actor.to_owned();
    next.changed_at = changed_at;
    next.review = false;
    c.apply(next);
    Ok(c.view(owner))
}
