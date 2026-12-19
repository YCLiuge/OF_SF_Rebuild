use super::{request, Fault, Principal, Reply, Service};
use crate::management::{
    self as admin,
    registry::{self, Access, Handler, Read, Write},
    Page,
};
use serde_json::Value;

fn page(v: &Value) -> Result<Page, Fault> {
    let page = Page {
        query: v["query"].as_str().unwrap_or("").trim().to_owned(),
        limit: v["limit"].as_i64().unwrap_or(40),
        offset: v["offset"].as_i64().unwrap_or(0),
    };
    if page.query.chars().count() > 128
        || !(1..=100).contains(&page.limit)
        || !(0..=1_000_000).contains(&page.offset)
    {
        return Err(Fault::bad());
    }
    Ok(page)
}

async fn read(
    kind: Read,
    manager: &admin::status::Manager,
    user: &Principal,
    name: &str,
    v: &Value,
) -> Result<Value, Fault> {
    let db = &manager.db;
    match kind {
        Read::Banners => admin::banners::list(db, v).await,
        Read::Snapshot => manager
            .run(name, page(v)?, user.can("accounts.list"))
            .await
            .map_err(|_| Fault(503, "storage_error")),
        Read::Actions => admin::actions::read(db, name, v).await,
        Read::Configuration => admin::configuration::read(db, name, v).await,
        Read::Mail => admin::mail::list(db, v).await,
        Read::Codes => admin::codes::list(db, v).await,
        Read::Reports => admin::reports::list(db, v).await,
        Read::Photos => admin::photos::list(db, v).await,
        Read::Rewards => admin::directory::rewards(v),
        Read::Sakura => admin::sakura::read().await,
    }
}

async fn write(
    kind: Write,
    s: &Service,
    user: &Principal,
    name: &str,
    v: &Value,
    expected: Option<&str>,
) -> Result<Value, Fault> {
    let db = &s.write;
    let actor = &user.name;
    match kind {
        Write::Banner => admin::banners::change(db, actor, name, v).await,
        Write::Actions | Write::Stop => admin::actions::write(db, actor, name, v).await,
        Write::Configuration => admin::configuration::write(db, actor, name, v, expected).await,
        Write::Account => admin::directory::change(db, actor, name, v).await,
        Write::Items => admin::directory::mutate(db, actor, v).await,
        Write::LifeLevels => admin::directory::maximize_life(db, actor, v).await,
        Write::Reset => admin::actions::reset(db, actor, v).await,
        Write::Mail => admin::mail::publish(db, actor, v).await,
        Write::Codes => admin::codes::change(db, actor, name, v).await,
        Write::Release => admin::releases::change(db, actor, name, v).await,
        Write::ModPublish => admin::mod_publish::execute(db, &s.identity, user, v).await,
        Write::Delivery => admin::delivery::execute(db, &s.identity, user, v).await,
        Write::Sakura => admin::sakura::edit(db, &s.identity, user, v).await,
        Write::Notice => admin::notices::write(db, actor, name, v).await,
        Write::ResolveReport => admin::reports::resolve(db, actor, v).await,
        Write::WithdrawPhoto => admin::photos::withdraw(db, actor, v).await,
        Write::Resize => s.reader.resize(db, actor, v).await,
        Write::Warn => s.reader.warn_update(db, actor, v).await,
        Write::Rules => {
            let mut tx = db.begin().await?;
            let v = admin::rules::change(&mut tx, actor, name, v, expected).await?;
            tx.commit().await?;
            Ok(v)
        }
    }
}

fn valid_revision(tag: &str) -> bool {
    tag.len() == 66
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag.as_bytes()[1..65]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

pub(super) async fn execute(
    s: &Service,
    user: &Principal,
    name: &str,
    method: &str,
    query: Option<&str>,
    expected: Option<&str>,
    body: &Value,
) -> Result<Reply, Fault> {
    let op = registry::get(name).ok_or(Fault::unknown())?;
    if !user.can(name) || (name=="safety.set" && !user.can("safety.get")) {
        return Err(Fault(403, "forbidden"));
    }
    if method != op.handler.method() {
        return Err(Fault(405, "invalid_method"));
    }
    match op.handler {
        Handler::Offline(_) => Err(Fault(409, "requires_stopped_realm_cli")),
        Handler::Read(kind) => {
            if expected.is_some() {
                return Err(Fault::bad());
            }
            let input = request::query(&op.input, query)?;
            let v = read(kind, &s.reader, user, name, &input).await?;
            let etag = op.versioned.then(|| admin::configuration::revision(&v));
            Ok(Reply {
                etag,
                ..Reply::new(v)
            })
        }
        Handler::Write(kind) => {
            if op.access == Access::OwnerImages
                && !user.root
                && body["images"].as_array().is_some_and(|v| !v.is_empty())
            {
                return Err(Fault(403, "forbidden"));
            }
            if query.is_some() || expected.is_some_and(|v| !op.versioned || !valid_revision(v)) {
                return Err(Fault::bad());
            }
            let v = write(kind, s, user, name, body, expected).await?;
            let invalidate = match kind {
                Write::ModPublish => body["action"] == "publish",
                Write::Delivery => body["action"] == "set",
                Write::Sakura => false,
                _ => true,
            };
            if invalidate {
                s.reader.invalidate().await;
            }
            Ok(Reply {
                stop_after_response: kind == Write::Stop,
                ..Reply::new(v)
            })
        }
    }
}
