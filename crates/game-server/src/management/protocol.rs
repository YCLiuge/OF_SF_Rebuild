//! HTTP endpoints compose the native panel, operator identity and application dispatch.
mod dispatch;
mod http;
mod openapi;
mod request;
mod session;

use super::{
    identity::{Authority, Principal},
    lifecycle::Control,
    notices,
    status::Manager,
    Fault, VERSION,
};
pub(super) use http::client;
use request::Request;
use serde_json::Value;
use sqlx::PgPool;
const MAX_BODY: usize = 64 * 1024;
// Only complete mail and redemption selections can exceed the JSON cap.
const REWARD_BODY: usize = 1024 * 1024;
const NOTICE_UPLOAD: &str = "/admin/v1/notice-images";
pub(super) struct Service {
    pub control: std::sync::Arc<Control>,
    pub live: Option<Live>,
    pub identity: Authority,
}
pub(super) struct Live {
    pub reader: Manager,
    pub write: PgPool,
}
struct Reply {
    value: Value,
    preview: Option<notices::Preview>,
    cookie: Option<String>,
    wrapped: bool,
    etag: Option<String>,
    transition_after_response: bool,
}
impl Reply {
    fn new(value: Value) -> Self {
        Self {
            value,
            preview: None,
            cookie: None,
            wrapped: true,
            etag: None,
            transition_after_response: false,
        }
    }
}

async fn route(
    r: &Request<'_>,
    data: &[u8],
    s: &Service,
    endpoint: &super::endpoint::Endpoint,
    origin: &str,
) -> Result<Reply, Fault> {
    let path = r
        .target
        .strip_prefix("/admin/v1/")
        .ok_or(Fault::unknown())?;
    let (path, qs) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    let body = r.body(origin, data)?;
    let cookie = s
        .identity
        .cookie(r.headers.get("cookie").copied(), &endpoint.cookie_name);
    if path == "auth/login" && r.method == "POST" && qs.is_none() {
        return session::login(s, endpoint, &body).await;
    }
    let user = s
        .identity
        .user(r.headers.get("authorization").copied(), cookie)
        .await?;
    if let Some(name) = path.strip_prefix("operations/") {
        return dispatch::execute(
            s,
            &user,
            name,
            r.method,
            qs,
            r.headers.get("if-match").copied(),
            &body,
        )
        .await;
    }
    if qs.is_some() {
        return Err(Fault::bad());
    }
    if let Some(digest) = path.strip_prefix("notice-images/") {
        if r.method != "GET" {
            return Err(Fault(405, "invalid_method"));
        }
        r.same_origin(origin)?;
        let live = s.live.as_ref().ok_or(Fault(409, "realm_not_running"))?;
        let preview = notices::preview(&live.reader.db, &user, digest).await?;
        return Ok(Reply { preview: Some(preview), ..Reply::new(Value::Null) });
    }
    session::route(s, endpoint, &user, cookie, r.method, path, &body).await
}
