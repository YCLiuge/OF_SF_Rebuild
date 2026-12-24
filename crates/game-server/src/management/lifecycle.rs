//! One transition per instance. Authorization and the durable audit must complete
//! before making the change visible. The HTTP writer wakes the host after its reply.
use super::{
    actions,
    identity::{Authority, Principal},
    Fault,
};
use serde_json::{json, Value};
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::sync::{watch, Mutex, Notify};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    Stopping,
    Standby,
    Starting,
    StartFailed,
    Exiting,
}

impl Phase {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Stopping | Self::Exiting => "stopping",
            Self::Standby => "standby",
            Self::Starting => "starting",
            Self::StartFailed => "start_failed",
        }
    }

    fn next(self, op: &str) -> Result<Self, Fault> {
        match (self, op) {
            (Self::Running, "realm.standby") => Ok(Self::Stopping),
            (Self::Standby | Self::StartFailed, "realm.start") => Ok(Self::Starting),
            // An upgrade may supersede a console request, never the reverse.
            (_, "realm.stop") if self != Self::Exiting => Ok(Self::Exiting),
            (_, "realm.standby" | "realm.start" | "realm.stop") => Err(Fault(409, "state_busy")),
            _ => Err(Fault::unknown()),
        }
    }
}

pub(crate) struct Control {
    phase: watch::Sender<Phase>,
    pending: Mutex<()>,
    acknowledged: Notify,
}

impl Control {
    pub(crate) fn new(phase: Phase) -> Arc<Self> {
        Arc::new(Self {
            phase: watch::channel(phase).0,
            pending: Mutex::new(()),
            acknowledged: Notify::new(),
        })
    }

    pub(crate) fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    pub(crate) fn exit(&self) {
        self.phase.send_replace(Phase::Exiting);
        self.acknowledge();
    }

    pub(crate) fn failed(&self) {
        self.phase.send_if_modified(|state| {
            if *state != Phase::Starting {
                return false;
            }
            *state = Phase::StartFailed;
            true
        });
    }

    pub(super) fn acknowledge(&self) {
        self.acknowledged.notify_one();
    }

    pub(crate) async fn wait(&self) {
        self.acknowledged.notified().await;
    }

    pub(super) async fn request(
        &self,
        authority: &Authority,
        user: &Principal,
        op: &str,
        body: &Value,
        live: Option<&PgPool>,
    ) -> Result<Value, Fault> {
        actions::only(body, &[])?;
        self.transition(op, async {
            let _permission = authority.operation_guard(user, op).await?;
            if let Some(db) = live {
                let mut tx = db.begin().await?;
                actions::audit(&mut tx, &user.name, op, None, "requested", "").await?;
                tx.commit().await?;
            } else if op != "realm.stop" || !authority.audit_idle_exit(&user.name).await? {
                // A standby exit can be audited in the operator store even when
                // an offline import or a starting worker owns the realm database.
                tokio::time::timeout(Duration::from_secs(5), audit_idle(&user.name, op))
                    .await
                    .map_err(|_| Fault(503, "storage_error"))??;
            }
            Ok(())
        })
        .await
    }

    async fn transition(
        &self,
        op: &str,
        audit: impl std::future::Future<Output = Result<(), Fault>>,
    ) -> Result<Value, Fault> {
        let _pending = self
            .pending
            .try_lock()
            .map_err(|_| Fault(409, "state_busy"))?;
        let phase = self.phase();
        let next = phase.next(op)?;
        audit.await?;
        // A signal received during I/O always wins over a request to restart.
        if !self.phase.send_if_modified(|current| {
            if *current != phase && !(next == Phase::Exiting && *current != Phase::Exiting) {
                return false;
            }
            *current = next;
            true
        }) {
            return Err(Fault(409, "state_busy"));
        }
        Ok(if next == Phase::Exiting {
            json!({"requested":true})
        } else {
            json!({"requested":true,"lifecycle":next.label()})
        })
    }
}

// Standby owns no realm-data pool or session lock. Protect even the short
// audit transaction against concurrent imports, maintenance and a second owner.
// The newly launched worker must independently acquire its normal generation.
async fn audit_idle(actor: &str, op: &str) -> Result<(), Fault> {
    let options: PgConnectOptions = std::env::var("OFSF_DATABASE_URL")
        .map_err(|_| Fault(503, "storage_error"))?
        .parse()?;
    let mut db =
        PgConnection::connect_with(&options.application_name("ofsf-realm-standby")).await?;
    let mut tx = db.begin().await?;
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(crate::realm_lease::PRIMARY)
        .fetch_one(&mut *tx)
        .await?;
    if !free {
        return Err(Fault(409, "state_busy"));
    }
    actions::audit(&mut tx, actor, op, None, "requested", "").await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Phase::*;

    #[test]
    fn commands_are_bound_to_their_source_state() {
        for state in [Running, Stopping, Standby, Starting, StartFailed, Exiting] {
            assert_eq!(
                state.next("realm.standby").ok(),
                (state == Running).then_some(Stopping)
            );
            assert_eq!(
                state.next("realm.start").ok(),
                matches!(state, Standby | StartFailed).then_some(Starting)
            );
            assert_eq!(
                state.next("realm.stop").ok(),
                (state != Exiting).then_some(Exiting)
            );
            assert!(state.next("realm.exec").is_err());
        }
        let commands: Vec<_> = crate::management::registry::all()
            .filter(|(_, op)| {
                matches!(
                    op.handler,
                    crate::management::registry::Handler::Write(
                        crate::management::registry::Write::Lifecycle
                    )
                )
            })
            .map(|(name, op)| {
                assert!(op.input["properties"].as_object().unwrap().is_empty());
                assert_eq!(op.input["additionalProperties"], false);
                name
            })
            .collect();
        assert_eq!(commands, ["realm.standby", "realm.start", "realm.stop"]);
    }

    #[tokio::test]
    async fn competing_commands_and_audit_failure_do_not_change_state() {
        let host = Control::new(Standby);
        let slow = host.transition("realm.start", std::future::pending());
        tokio::pin!(slow);
        tokio::select! {
            biased;
            _ = &mut slow => panic!("audit still pending"),
            _ = tokio::task::yield_now() => (),
        }
        let rejected = host
            .transition("realm.start", async { panic!("duplicate must not audit") })
            .await;
        assert!(matches!(rejected, Err(Fault(409, "state_busy"))));
        assert_eq!(host.phase(), Standby);
        let live = Control::new(Running);
        assert!(live
            .transition("realm.standby", async { Err(Fault(503, "storage_error")) })
            .await
            .is_err());
        assert_eq!(live.phase(), Running);
        let reply = live
            .transition("realm.standby", async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(reply, json!({"requested":true,"lifecycle":"stopping"}));
        assert!(tokio::time::timeout(Duration::from_millis(10), live.wait())
            .await
            .is_err());
        live.acknowledge();
        live.wait().await;
        let stop = live
            .transition("realm.stop", async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(stop, json!({"requested":true}));
        assert_eq!(live.phase(), Exiting);
    }

    #[tokio::test]
    async fn failed_start_can_retry_but_process_exit_wins() {
        let host = Control::new(Standby);
        for _ in 0..2 {
            let reply = host
                .transition("realm.start", async { Ok(()) })
                .await
                .unwrap();
            assert_eq!(reply, json!({"requested":true,"lifecycle":"starting"}));
            host.failed();
            assert_eq!(host.phase(), StartFailed);
        }
        assert!(host
            .transition("realm.start", async {
                host.exit();
                Ok(())
            })
            .await
            .is_err());
        host.failed();
        assert_eq!(host.phase(), Exiting);
    }
}
