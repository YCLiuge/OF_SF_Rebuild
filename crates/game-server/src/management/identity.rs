use super::{actions, registry, Fault};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::random;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use unicode_normalization::UnicodeNormalization;
pub(super) mod delegation;

// Only root may delegate external services, arena control, code updates or global enforcement.
const DIRECT_ONLY: &[&str] = &[super::mod_publish::OP, super::sakura::VIEW, super::sakura::MANAGE,
    super::deck::VIEW, super::deck::MANAGE,
    super::partners::VIEW, super::partners::MANAGE,
    "safety.set", "realm.standby", "realm.start", "realm.stop"];

pub(super) struct Principal {
    pub name: String,
    pub root: bool,
    pub permissions: Vec<String>,
    revision: i64,
    expires: Option<i64>,
}
impl Principal {
    pub(super) fn revision(&self) -> i64 {
        self.revision
    }
    fn can_grant(&self, name: &str) -> bool {
        grantable(name) && self.can(name) && (self.root || !DIRECT_ONLY.contains(&name))
    }
    pub fn can(&self, name: &str) -> bool {
        self.root || (grantable(name) && self.permissions.iter().any(|p| p == name))
    }
    pub fn public(&self) -> Value {
        json!({"username":self.name,"role":if self.root{"root"}else{"operator"},"operations":self.permissions,"revision":self.revision,"expires_at":self.expires})
    }
}
pub(super) struct Authority {
    bearer: [u8; 32],
    pool: Option<PgPool>,
    workers: Arc<Semaphore>,
    attempts: Mutex<VecDeque<Instant>>,
}
fn all() -> Vec<String> {
    registry::all().map(|(name, _)| name.to_owned())
        .chain([delegation::CREATE.to_owned(), delegation::DELETE.to_owned()]).collect()
}
fn grantable(name: &str) -> bool {
    matches!(name, delegation::CREATE | delegation::DELETE)
        || registry::get(name).is_some_and(|op| op.access.grantable())
}
fn spelling(name: &str) -> Result<String, Fault> {
    let normalized: String = name.nfkc().collect();
    let valid_char = |c: char| c.is_ascii_alphanumeric() || "_.-".contains(c)
        || matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}');
    if !(3..=40).contains(&name.chars().count()) || !(3..=40).contains(&normalized.chars().count())
        || !normalized.chars().all(valid_char) {
        return Err(Fault::bad());
    }
    Ok(normalized.to_ascii_lowercase())
}
pub(super) async fn hash(
    s: String,
    salt: Vec<u8>,
    workers: &Arc<Semaphore>,
) -> Result<Vec<u8>, Fault> {
    if !(8..=128).contains(&s.chars().count()) {
        return Err(Fault::bad());
    }
    let slot = workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| Fault(429, "rate_limited"))?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let mut out = vec![0; 32];
        scrypt::scrypt(
            s.as_bytes(),
            &salt,
            &scrypt::Params::new(15, 8, 1, 32).unwrap(),
            &mut out,
        )
        .map_err(|_| Fault(500, "storage_error"))?;
        Ok(out)
    })
    .await
    .map_err(|_| Fault(503, "storage_error"))?
}
fn row(r: &sqlx::postgres::PgRow, expires: Option<i64>) -> Principal {
    let root = r.get::<bool, _>("is_root");
    Principal {
        name: r.get("username"),
        root,
        permissions: if root { all() } else { r.get("permissions") },
        revision: r.get("revision"),
        expires,
    }
}
fn operator_summary(r: &sqlx::postgres::PgRow) -> Value {
    let mut account = row(r, None).public();
    account["created_by"] = json!(r.get::<Option<String>,_>("created_by"));
    account["delegated_by"] = json!(r.get::<Option<String>,_>("delegated_by"));
    account["direct_permissions"] = json!(r.get::<Vec<String>,_>("direct_permissions"));
    account
}
fn permissions(v: &Value) -> Result<Vec<String>, Fault> {
    let entries = v
        .as_array()
        .filter(|a| a.len() <= 128)
        .ok_or(Fault::bad())?;
    let mut allowed = Vec::new();
    for item in entries {
        let s = item
            .as_str()
            .filter(|s| grantable(s))
            .ok_or(Fault::bad())?
            .to_owned();
        if allowed.contains(&s) {
            return Err(Fault::bad());
        }
        allowed.push(s);
    }
    allowed.sort();
    Ok(allowed)
}
impl Authority {
    pub async fn open(bearer: [u8; 32], initialize: bool) -> anyhow::Result<Self> {
        let workers = Arc::new(Semaphore::new(2));
        let pool = if let Ok(dsn) = std::env::var("OFSF_OPERATOR_DATABASE_URL") {
            let db = PgPoolOptions::new()
                .max_connections(2)
                .acquire_timeout(Duration::from_secs(2))
                .connect_lazy_with(dsn.parse::<sqlx::postgres::PgConnectOptions>()?
                    .application_name("ofsf-operators")
                    .options([("statement_timeout","5s"),("lock_timeout","2s"),("idle_in_transaction_session_timeout","8s")]));
            // The live service already initialized this store. Standby must not
            // bootstrap users or depend on an immediate database connection.
            if !initialize {
                return Ok(Self { bearer, pool: Some(db), workers, attempts: Default::default() });
            }
            sqlx::raw_sql("CREATE TABLE IF NOT EXISTS of_manager_operators(username text PRIMARY KEY,is_root boolean NOT NULL DEFAULT false,
                salt bytea NOT NULL,verifier bytea NOT NULL,permissions text[] NOT NULL DEFAULT '{}',revision bigint NOT NULL DEFAULT 1);
                CREATE TABLE IF NOT EXISTS of_manager_sessions(digest bytea PRIMARY KEY,username text NOT NULL REFERENCES of_manager_operators(username) ON DELETE CASCADE,
                expires timestamptz NOT NULL); CREATE INDEX IF NOT EXISTS of_manager_sessions_user ON of_manager_sessions(username);
                CREATE TABLE IF NOT EXISTS of_manager_identity_audit(seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,at timestamptz DEFAULT now(),actor text NOT NULL,
                action text NOT NULL,target text NOT NULL);
                ALTER TABLE of_manager_operators ADD COLUMN IF NOT EXISTS created_by text;
                ALTER TABLE of_manager_operators ADD COLUMN IF NOT EXISTS delegated_by text;
                ALTER TABLE of_manager_operators ADD COLUMN IF NOT EXISTS direct_permissions text[] NOT NULL DEFAULT '{}';
                CREATE SEQUENCE IF NOT EXISTS of_manager_operator_revision START WITH 1000000000 MAXVALUE 9007199254740991;
                CREATE INDEX IF NOT EXISTS of_manager_delegates ON of_manager_operators(delegated_by) WHERE delegated_by IS NOT NULL;
                CREATE INDEX IF NOT EXISTS of_manager_creators ON of_manager_operators(created_by) WHERE created_by IS NOT NULL;").execute(&db).await?;
            if let Ok(pwd) = std::env::var("OFSF_ADMIN_INITIAL_PASSWORD") {
                let salt = random::<[u8; 16]>().to_vec();
                let verifier = hash(pwd, salt.clone(), &workers)
                    .await
                    .map_err(|_| anyhow::anyhow!("invalid initial administrator password"))?;
                let mut tx = db.begin().await?;
                sqlx::query("INSERT INTO of_manager_operators(username,is_root,salt,verifier) VALUES('root',true,$1,$2) ON CONFLICT (username) DO NOTHING")
                    .bind(salt).bind(verifier).execute(&mut *tx).await?;
                let core: bool = sqlx::query_scalar(
                    "SELECT is_root FROM of_manager_operators WHERE username='root' FOR SHARE",
                ).fetch_one(&mut *tx).await?;
                anyhow::ensure!(core, "operator bootstrap conflict: the reserved username 'root' belongs to an ordinary operator");
                tx.commit().await?;
            }
            Some(db)
        } else {
            None
        };
        Ok(Self {
            bearer,
            pool,
            workers,
            attempts: Default::default(),
        })
    }
    pub(super) async fn audit_idle_exit(&self, name: &str) -> Result<bool, Fault> {
        let Some(db) = &self.pool else { return Ok(false) };
        sqlx::query("INSERT INTO of_manager_identity_audit(actor,action,target) VALUES($1,'realm.stop','standby')")
            .bind(name).execute(db).await?;
        Ok(true)
    }
    fn db(&self) -> Result<&PgPool, Fault> {
        self.pool
            .as_ref()
            .ok_or(Fault(503, "operator_store_unconfigured"))
    }
    pub fn cookie<'a>(&self, header: Option<&'a str>, name:&str) -> Option<&'a str> {
        let mut tokens = header?
            .split(';')
            .filter_map(|p| p.trim().split_once('='))
            .filter_map(|(k, v)| (k == name).then_some(v));
        let token = tokens.next()?;
        (tokens.next().is_none() && token.len() == 43).then_some(token)
    }
    pub async fn user(&self, auth: Option<&str>, cookie: Option<&str>) -> Result<Principal, Fault> {
        if let Some(header) = auth {
            let input: [u8; 32] = Sha256::digest(header.as_bytes()).into();
            return if bool::from(self.bearer.ct_eq(&input)) {
                Ok(Principal {
                    name: "root".into(),
                    root: true,
                    permissions: all(),
                    revision: 1,
                    expires: None,
                })
            } else {
                Err(Fault(401, "unauthorized"))
            };
        }
        let session = cookie.ok_or(Fault(401, "unauthorized"))?;
        let r=sqlx::query("SELECT o.*,extract(epoch FROM s.expires)::bigint AS expiry FROM of_manager_sessions s JOIN of_manager_operators o USING(username)
            WHERE digest=$1 AND expires>now()").bind(Sha256::digest(session.as_bytes()).to_vec()).fetch_optional(self.db()?).await?.ok_or(Fault(401,"unauthorized"))?;
        Ok(row(&r, Some(r.get("expiry"))))
    }
    pub async fn login(&self, v: &Value) -> Result<(String, Value), Fault> {
        actions::only(v, &["username", "password"])?;
        let name = spelling(actions::text(v, "username", 40)?)?;
        let pwd = v["password"].as_str().ok_or(Fault::bad())?.to_owned();
        {
            let mut q = self.attempts.lock().unwrap();
            while q
                .front()
                .is_some_and(|t| t.elapsed() > Duration::from_secs(60))
            {
                q.pop_front();
            }
            if q.len() >= 20 {
                return Err(Fault(429, "rate_limited"));
            }
            q.push_back(Instant::now());
        }
        let db = self.db()?;
        let found = sqlx::query(
            "SELECT salt,verifier,revision FROM of_manager_operators WHERE username=$1",
        )
        .bind(&name)
        .fetch_optional(db)
        .await?;
        let salt = found
            .as_ref()
            .map_or_else(|| vec![0; 16], |r| r.get("salt"));
        let verifier = hash(pwd, salt, &self.workers).await?;
        let found = found.ok_or(Fault(401, "invalid_credentials"))?;
        if !bool::from(verifier.ct_eq(&found.get::<Vec<u8>, _>("verifier"))) {
            return Err(Fault(401, "invalid_credentials"));
        }
        let mut tx = db.begin().await?;
        let r = sqlx::query(
            "SELECT * FROM of_manager_operators WHERE username=$1 AND revision=$2 FOR SHARE",
        )
        .bind(&name)
        .bind(found.get::<i64, _>("revision"))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Fault(401, "invalid_credentials"))?;
        let token = URL_SAFE_NO_PAD.encode(random::<[u8; 32]>());
        sqlx::query("DELETE FROM of_manager_sessions WHERE expires<=now()")
            .execute(&mut *tx)
            .await?;
        let expiry:i64=sqlx::query_scalar("INSERT INTO of_manager_sessions VALUES($1,$2,now()+interval '8 hours') RETURNING extract(epoch FROM expires)::bigint")
            .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(&name).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok((token, row(&r, Some(expiry)).public()))
    }
    pub async fn logout(&self, token: Option<&str>) -> Result<(), Fault> {
        if let Some(t) = token {
            sqlx::query("DELETE FROM of_manager_sessions WHERE digest=$1")
                .bind(Sha256::digest(t.as_bytes()).to_vec())
                .execute(self.db()?)
                .await?;
        }
        Ok(())
    }
    pub async fn operators(&self, actor: &Principal) -> Result<Value, Fault> {
        let rows=sqlx::query("SELECT username,is_root,permissions,revision,created_by,delegated_by,direct_permissions FROM of_manager_operators
            WHERE $1 OR created_by=$2 ORDER BY username").bind(actor.root).bind(&actor.name).fetch_all(self.db()?).await?;
        let accounts: Vec<_> = rows.iter().map(|r| {
            let mut account = operator_summary(r);
            account["can_delete"] = json!(can_delete(actor, r));
            account
        }).collect();
        Ok(
            json!({"accounts":accounts,"can_create":actor.can(delegation::CREATE),
                "grantable_operations":all().into_iter().filter(|s|actor.can_grant(s)).collect::<Vec<_>>()}),
        )
    }
    pub async fn edit(&self, actor: &Principal, create: bool, v: &Value) -> Result<Value, Fault> {
        actions::only(
            v,
            if create {
                &["username", "password", "operations"]
            } else {
                &["username", "operations", "revision"]
            },
        )?;
        let name = spelling(actions::text(v, "username", 40)?)?;
        if name == "root" {
            return Err(if create { Fault(409, "already_exists") } else { Fault(403, "forbidden") });
        }
        let ops = permissions(&v["operations"])?;
        for (write, read, error) in [
            (super::deck::MANAGE, super::deck::VIEW, "deck_view_required"),
            (super::partners::MANAGE, super::partners::VIEW, "partners_view_required"),
            (super::sakura::MANAGE, super::sakura::VIEW, "sakura_view_required"),
            ("safety.set", "safety.get", "safety_view_required"),
            ("incidents.review", "incidents.list", "incident_view_required"),
        ] {
            if ops.iter().any(|p| p == write) && !ops.iter().any(|p| p == read) {
                return Err(Fault(400, error));
            }
        }
        if !actor.root && (!create || !actor.can(delegation::CREATE) || !ops.iter().all(|p| actor.can_grant(p))) {
            return Err(Fault(403,"forbidden"));
        }
        let db = self.db()?;
        let credentials = if create {
            let salt = random::<[u8; 16]>().to_vec();
            let h = hash(
                actions::text(v, "password", 128)?.into(),
                salt.clone(),
                &self.workers,
            )
            .await?;
            Some((salt, h))
        } else {
            None
        };
        let mut tx = db.begin().await?;
        delegation::lock(&mut tx).await?;
        let mut impact = None;
        if let Some((salt, h)) = credentials {
            delegation::check_creator(&mut tx, actor, &ops).await?;
            let count=sqlx::query("INSERT INTO of_manager_operators(username,salt,verifier,permissions,created_by,delegated_by,revision)
                VALUES($1,$2,$3,$4,$5,$6,nextval('of_manager_operator_revision')) ON CONFLICT DO NOTHING")
                .bind(&name).bind(salt).bind(h).bind(&ops).bind(&actor.name)
                .bind((!actor.root).then_some(&actor.name)).execute(&mut *tx).await?.rows_affected();
            if count != 1 {
                return Err(Fault(409, "already_exists"));
            }
        } else {
            let old=sqlx::query("SELECT is_root,permissions,revision FROM of_manager_operators WHERE username=$1 FOR UPDATE").bind(&name).fetch_optional(&mut *tx).await?.ok_or(Fault(404,"not_found"))?;
            if old.get::<bool, _>("is_root") {
                return Err(Fault(403, "forbidden"));
            }
            if old.get::<i64, _>("revision") != v["revision"].as_i64().ok_or(Fault::bad())? {
                return Err(Fault(409, "revision_conflict"));
            }
            let previous=old.get::<Vec<String>, _>("permissions");
            if previous != ops {
                impact = Some(delegation::replace(&mut tx, &name, &previous, &ops).await?);
            }
        }
        sqlx::query("INSERT INTO of_manager_identity_audit(actor,action,target) VALUES($1,$2,$3)")
            .bind(&actor.name)
            .bind(if create {
                "operators.create"
            } else {
                "operators.permissions"
            })
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        let r = sqlx::query("SELECT * FROM of_manager_operators WHERE username=$1")
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut result=operator_summary(&r);
        result["can_delete"] = json!(can_delete(actor, &r));
        if let Some((descendants,sessions))=impact {
            result["affected_descendants"]=json!(descendants);
            result["expired_sessions"]=json!(sessions);
        }
        Ok(result)
    }

    pub async fn delete(&self, actor: &Principal, body: &Value) -> Result<Value, Fault> {
        actions::only(body, &["username", "revision"])?;
        let name = spelling(actions::text(body, "username", 40)?)?;
        let revision = body["revision"].as_i64().ok_or(Fault::bad())?;
        if name == "root" || name == actor.name || !actor.can(delegation::DELETE) {
            return Err(Fault(403, "forbidden"));
        }
        let mut tx = self.db()?.begin().await?;
        delegation::lock(&mut tx).await?;
        delegation::check_grant(&mut tx, actor, delegation::DELETE, &[]).await?;
        let target = sqlx::query(
            "SELECT username,is_root,created_by,permissions,revision FROM of_manager_operators
             WHERE username=$1 AND ($2 OR created_by=$3) FOR UPDATE",
        )
        .bind(&name)
        .bind(actor.root)
        .bind(&actor.name)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(if actor.root { Fault(404, "not_found") } else { Fault(403, "forbidden") })?;
        if !can_delete(actor, &target) {
            return Err(Fault(403, "forbidden"));
        }
        if target.get::<i64, _>("revision") != revision {
            return Err(Fault(409, "revision_conflict"));
        }
        let previous: Vec<String> = target.get("permissions");
        let (descendants, expired_sessions) = delegation::replace(&mut tx, &name, &previous, &[]).await?;
        // The audit retains the former creator. Freeing a login name must not
        // transfer ownership or delegation links to a future account with that name.
        sqlx::query("UPDATE of_manager_operators SET
            created_by=CASE WHEN created_by=$1 THEN NULL ELSE created_by END,
            delegated_by=CASE WHEN delegated_by=$1 THEN NULL ELSE delegated_by END
            WHERE created_by=$1 OR delegated_by=$1")
            .bind(&name).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM of_manager_operators WHERE username=$1")
            .bind(&name).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO of_manager_identity_audit(actor,action,target) VALUES($1,$2,$3)")
            .bind(&actor.name).bind(delegation::DELETE).bind(&name).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(json!({"username":name,"deleted":true,"affected_descendants":descendants,"expired_sessions":expired_sessions}))
    }

    // Do the potentially slow file verification before taking this lock. A revocation
    // or deletion must serialize with the final pointer swap, even across managers.
    pub(super) async fn operation_guard(
        &self,
        actor: &Principal,
        operation: &str,
    ) -> Result<Option<sqlx::Transaction<'static, sqlx::Postgres>>, Fault> {
        if actor.root {
            return Ok(None);
        }
        let mut tx = self.db()?.begin().await?;
        let current: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM of_manager_operators WHERE username=$1 AND revision=$2
             AND $3=ANY(permissions) AND $4 > extract(epoch FROM now())::bigint FOR SHARE",
        )
        .bind(&actor.name)
        .bind(actor.revision)
        .bind(operation)
        .bind(actor.expires)
        .fetch_optional(&mut *tx)
        .await?;
        current.ok_or(Fault(403, "forbidden"))?;
        Ok(Some(tx))
    }
}

fn can_delete(actor: &Principal, row: &sqlx::postgres::PgRow) -> bool {
    let username: &str = row.get("username");
    let created_by: Option<&str> = row.get("created_by");
    username != "root" && username != actor.name && !row.get::<bool, _>("is_root")
        && actor.can(delegation::DELETE)
        && (actor.root || (created_by == Some(actor.name.as_str())
            && !row.get::<Vec<String>, _>("permissions").iter().any(|op| DIRECT_ONLY.contains(&op.as_str()))))
}

#[test]
fn only_root_can_delegate_direct_permissions() {
    for &op in DIRECT_ONLY {
    let mut user = Principal {
        name: "author".into(), root: false, permissions: vec![delegation::CREATE.into()],
        revision: 1, expires: None,
    };
    assert!(!user.can(op));
    user.permissions.push(op.into());
    assert!(user.can(op));
    assert!(!user.can_grant(op));
    assert!(user.can_grant(delegation::CREATE));
    user.root = true;
    assert!(user.can_grant(op));
    }
}
