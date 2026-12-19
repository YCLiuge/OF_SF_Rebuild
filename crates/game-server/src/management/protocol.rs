//! HTTP endpoints compose the native panel, operator identity and application dispatch.
mod dispatch;
mod http;
mod openapi;
mod request;
mod session;

use super::{
    identity::{Authority, Principal},
    status::Manager,
    Fault, VERSION,
};
pub(super) use http::client;
use request::Request;
use serde_json::Value;
use sqlx::PgPool;
const MAX_BODY: usize = 64 * 1024;
pub(super) struct Service {
    pub shutdown: std::sync::Arc<tokio::sync::Notify>,
    pub reader: Manager,
    pub write: PgPool,
    pub identity: Authority,
}
struct Reply {
    value: Value,
    cookie: Option<String>,
    wrapped: bool,
    etag: Option<String>,
    stop_after_response: bool,
}
impl Reply {
    fn new(value: Value) -> Self {
        Self {
            value,
            cookie: None,
            wrapped: true,
            etag: None,
            stop_after_response: false,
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
    session::route(s, endpoint, &user, cookie, r.method, path, &body).await
}
