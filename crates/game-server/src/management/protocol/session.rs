use super::{openapi, Fault, Principal, Reply, Service};
use crate::management::actions;
use crate::management::endpoint::Endpoint;
use crate::management::identity::delegation::{CREATE, DELETE};
use serde_json::{json, Value};

fn set_cookie(endpoint: &Endpoint, token: &str, age: u32) -> String {
    let secure = if endpoint.secure() { "; Secure" } else { "" };
    format!(
        "{}={token}; Path=/admin/v1; HttpOnly; SameSite=Strict; Max-Age={age}{secure}",
        endpoint.cookie_name
    )
}
pub(super) async fn login(s: &Service, endpoint: &Endpoint, body: &Value) -> Result<Reply, Fault> {
    let (token, mut user) = s.identity.login(body).await?;
    user["lifecycle"] = json!(s.control.phase().label());
    Ok(Reply {
        cookie: Some(set_cookie(endpoint, &token, 28800)),
        ..Reply::new(user)
    })
}
pub(super) async fn route(
    s: &Service,
    endpoint: &Endpoint,
    user: &Principal,
    cookie: Option<&str>,
    method: &str,
    path: &str,
    body: &Value,
) -> Result<Reply, Fault> {
    if path.starts_with("operators") {
        let authorized = match (method, path) {
            ("GET", "operators") => user.can(CREATE) || user.can(DELETE),
            ("POST", "operators") => user.can(CREATE),
            ("POST", "operators/delete") => user.can(DELETE),
            _ => user.root,
        };
        if !authorized {
            return Err(Fault(403, "forbidden"));
        }
    }
    match (method, path) {
        ("GET", "workbenches") => Ok(Reply::new(super::super::panel::workbenches(user))),
        ("GET", "schema" | "auth/session") => {
            let mut v = if path == "schema" { openapi::schema(user) } else { user.public() };
            v["lifecycle"] = json!(s.control.phase().label());
            Ok(Reply::new(v))
        }
        ("GET", "openapi.json") => Ok(Reply {
            value: openapi::document(user, &endpoint.cookie_name),
            wrapped: false,
            ..Reply::new(Value::Null)
        }),
        ("POST", "auth/logout") => {
            actions::only(body, &[])?;
            s.identity.logout(cookie).await?;
            Ok(Reply {
                value: json!({"logged_out":true}),
                cookie: Some(set_cookie(endpoint, "", 0)),
                ..Reply::new(Value::Null)
            })
        }
        ("GET", "operators") => Ok(Reply::new(s.identity.operators(user).await?)),
        ("POST", "operators/delete") => Ok(Reply::new(s.identity.delete(user, body).await?)),
        ("POST", "operators" | "operators/permissions") => Ok(Reply::new(
            s.identity
                .edit(user, path == "operators", body)
                .await?,
        )),
        _ => Err(Fault::unknown()),
    }
}
