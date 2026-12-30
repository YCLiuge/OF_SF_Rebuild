use super::{Fault, MAX_BODY};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) struct Request<'a> {
    pub(super) method: &'a str,
    pub(super) target: &'a str,
    pub(super) headers: BTreeMap<String, &'a str>,
    pub(super) len: usize,
    pub(super) persistent: bool,
}
pub(super) fn parse(raw: &str) -> Result<Request<'_>, Fault> {
    let mut lines = raw
        .strip_suffix("\r\n\r\n")
        .ok_or(Fault::bad())?
        .split("\r\n");
    let mut first = lines.next().ok_or(Fault::bad())?.split(' ');
    let (method, target, ver) = (
        first.next().ok_or(Fault::bad())?,
        first.next().ok_or(Fault::bad())?,
        first.next().ok_or(Fault::bad())?,
    );
    if first.next().is_some() || !matches!(ver, "HTTP/1.0" | "HTTP/1.1") {
        return Err(Fault::bad());
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        let (k, v) = line.split_once(':').ok_or(Fault::bad())?;
        if k.is_empty()
            || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || headers.insert(k.to_ascii_lowercase(), v.trim()).is_some()
        {
            return Err(Fault::bad());
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(Fault::bad());
    }
    let len = headers
        .get("content-length")
        .map(|n| n.parse().map_err(|_| Fault::bad()))
        .transpose()?
        .unwrap_or(0);
    let limit = match (method, target) {
        ("POST", super::NOTICE_UPLOAD) => super::notices::MAX_IMAGE,
        ("POST", "/admin/v1/operations/mail.send" | "/admin/v1/operations/codes.issue") => {
            super::REWARD_BODY
        }
        _ => MAX_BODY,
    };
    if len > limit {
        return Err(Fault(413, "payload_too_large"));
    }
    if method == "GET" && len != 0 {
        return Err(Fault::bad());
    }
    let connection = headers.get("connection").copied().unwrap_or("");
    let has_token = |name| {
        connection
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case(name))
    };
    Ok(Request {
        method,
        target,
        persistent: !has_token("close") && (ver == "HTTP/1.1" || has_token("keep-alive")),
        headers,
        len,
    })
}

impl Request<'_> {
    pub(super) fn same_origin(&self, origin: &str) -> Result<(), Fault> {
        if self.headers.get("origin").is_some_and(|v| !v.eq_ignore_ascii_case(origin))
            || self.headers.get("sec-fetch-site").is_some_and(|v| !matches!(*v, "same-origin" | "none"))
        {
            return Err(Fault(403, "invalid_origin"));
        }
        Ok(())
    }

    pub(super) fn image_type(&self, origin: &str) -> Result<&'static str, Fault> {
        self.same_origin(origin)?;
        let mime = self.headers.get("content-type").copied().unwrap_or_default();
        if mime.eq_ignore_ascii_case("image/png") {
            Ok("image/png")
        } else if mime.eq_ignore_ascii_case("image/jpeg") {
            Ok("image/jpeg")
        } else {
            Err(Fault(415, "unsupported_media_type"))
        }
    }

    pub(super) fn body(&self, origin: &str, data: &[u8]) -> Result<Value, Fault> {
        Ok(if self.method == "POST" {
            if self
                .headers
                .get("origin")
                .is_some_and(|v| !v.eq_ignore_ascii_case(origin))
            {
                return Err(Fault(403, "invalid_origin"));
            }
            if !self.headers.get("content-type").is_some_and(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            }) {
                return Err(Fault(415, "unsupported_media_type"));
            }
            let v: Value = serde_json::from_slice(data).map_err(|_| Fault::bad())?;
            if !v.is_object() {
                return Err(Fault::bad());
            }
            v
        } else {
            json!({})
        })
    }
}
#[test]
fn only_raw_notice_upload_accepts_a_large_image() {
    let max = super::notices::MAX_IMAGE;
    for (target, len, ok) in [
        (super::NOTICE_UPLOAD, max, true),
        (super::NOTICE_UPLOAD, max + 1, false),
        ("/admin/v1/notice-images/", max, false),
        ("/admin/v1/notice-images?x", max, false),
        ("/admin/v1/operations/notice.publish", MAX_BODY + 1, false),
        ("/admin/v1/operations/notice.edit", MAX_BODY + 1, false),
    ] {
        let head = format!("POST {target} HTTP/1.1\r\nContent-Length: {len}\r\n\r\n");
        assert_eq!(parse(&head).is_ok(), ok);
    }
}
#[test]
fn only_reward_posts_accept_full_catalogues() {
    fn accepted(method: &str, name: &str, n: usize) -> bool {
        parse(&format!(
            "{method} /admin/v1/operations/{name} HTTP/1.1\r\nContent-Length: {n}\r\n\r\n"
        ))
        .is_ok()
    }
    for name in ["codes.issue", "mail.send"] {
        assert!(accepted("POST", name, super::REWARD_BODY));
        assert!(!accepted("POST", name, super::REWARD_BODY + 1));
        assert!(!accepted("GET", name, MAX_BODY + 1));
    }
    for name in [
        "accounts.items.mutate",
        "codes.issue-extra",
        "mail.send?bulk=1",
        "mail.send/",
    ] {
        assert!(!accepted("POST", name, MAX_BODY + 1));
    }
}

fn component(raw: &str) -> Result<String, Fault> {
    let mut out = Vec::new();
    let mut bytes = raw.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let hi = (bytes.next().ok_or(Fault::bad())? as char)
                    .to_digit(16)
                    .ok_or(Fault::bad())?;
                let lo = (bytes.next().ok_or(Fault::bad())? as char)
                    .to_digit(16)
                    .ok_or(Fault::bad())?;
                (hi * 16 + lo) as u8
            }
            v => v,
        });
    }
    String::from_utf8(out).map_err(|_| Fault::bad())
}
pub(super) fn query(schema: &Value, parts: Option<&str>) -> Result<Value, Fault> {
    let mut v = json!({});
    let props = &schema["properties"];
    if let Some(parts) = parts {
        for pair in parts.split('&') {
            let (k, s) = pair.split_once('=').ok_or(Fault::bad())?;
            let k = component(k)?;
            let s = component(s)?;
            if props.get(&k).is_none() || v.get(&k).is_some() || s.contains('\0') {
                return Err(Fault::bad());
            }
            v[&k] = match props[&k]["type"].as_str() {
                Some("string") => json!(s),
                Some(kind) => {
                    let value: Value = serde_json::from_str(&s).map_err(|_| Fault::bad())?;
                    if !match kind {
                        "integer" => value.is_i64(),
                        "boolean" => value.is_boolean(),
                        "number" => value.is_number(),
                        "array" => value.is_array(),
                        "object" => value.is_object(),
                        _ => false,
                    } {
                        return Err(Fault::bad());
                    }
                    value
                }
                None => return Err(Fault::bad()),
            };
        }
    }
    Ok(v)
}
