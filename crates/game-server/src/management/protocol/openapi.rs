use super::{Principal, MAX_BODY};
use crate::management::identity::delegation::{CREATE, DELETE};
use crate::management::registry;
use serde_json::{json, Value};

fn entry(id: &str) -> Value {
    json!({
        "operationId":id,
        "responses":{
            "200":{"description":"Success","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Result"}}}},
            "default":{"description":"Request failed","content":{"application/json":{"schema":{"$ref":"#/components/schemas/Error"}}}}
        }
    })
}

fn input(schema: Value) -> Value {
    json!({"required":true,"content":{"application/json":{"schema":schema}}})
}

// Non-root editors can keep or clear attachments, but cannot read a host path.
fn input_for(op: &registry::Operation, user: &Principal) -> Value {
    let mut schema = op.input.clone();
    if op.handler == registry::Handler::Write(registry::Write::Codes) && !user.can("codes.withdraw")
    {
        if let Some(fields) = schema["properties"].as_object_mut() {
            fields.remove("enabled");
        }
    }
    if op.access == registry::Access::OwnerImages && !user.root {
        if let Some(images) = schema["properties"].get_mut("images") {
            images["maxItems"] = json!(0);
        }
    }
    schema
}

pub(super) fn document(user: &Principal, cookie_name: &str) -> Value {
    let mut paths = json!({});
    let mut login = entry("login");
    login["security"] = json!([]);
    let credentials = json!({"type":"object","required":["username","password"],"properties":{
        "username":{"type":"string"},"password":{"type":"string","format":"password","writeOnly":true}}});
    login["requestBody"] = input(credentials.clone());
    paths["/admin/v1/auth/login"]["post"] = login;
    paths["/admin/v1/auth/session"]["get"] = entry("session");
    let mut logout = entry("logout");
    logout["requestBody"] = input(json!({"type":"object","maxProperties":0}));
    paths["/admin/v1/auth/logout"]["post"] = logout;
    paths["/admin/v1/schema"]["get"] = entry("getAdminSchema");
    paths["/admin/v1/workbenches"]["get"] = entry("listWorkbenches");
    let mut this = entry("getOpenAPI");
    this["responses"]["200"]["content"]["application/json"]["schema"] = json!({"type":"object"});
    paths["/admin/v1/openapi.json"]["get"] = this;
    if user.can("maintenance.list") {
        let mut preview = entry("previewNoticeImage");
        preview["parameters"] = json!([{"name":"sha256","in":"path","required":true,
            "schema":{"type":"string","pattern":"^[0-9a-f]{64}$"}}]);
        preview["responses"]["200"] = json!({"description":"Private announcement image preview",
            "content":{"image/png":{}}});
        paths["/admin/v1/notice-images/{sha256}"]["get"] = preview;
    }
    if user.root {
        let mut upload = entry("uploadNoticeImage");
        upload["summary"] = json!("Temporarily stage one PNG or JPEG, then attach its sha256 with notice.publish or notice.edit.");
        upload["x-max-input-bytes"] = json!(super::notices::MAX_IMAGE);
        upload["requestBody"] = json!({"required":true,"content":{"image/png":{},"image/jpeg":{}}});
        paths[super::NOTICE_UPLOAD]["post"] = upload;
    }
    let permissions = json!({"type":"array","items":{"type":"string"},"uniqueItems":true});
    if user.can(CREATE) || user.can(DELETE) {
        paths["/admin/v1/operators"]["get"] = entry("listOperators");
    }
    if user.can(CREATE) {
        let mut create = entry("createOperator");
        let mut fields = credentials;
        fields["required"] = json!(["username", "password", "operations"]);
        fields["properties"]["operations"] = permissions.clone();
        create["requestBody"] = input(fields);
        paths["/admin/v1/operators"]["post"] = create;
    }
    if user.can(DELETE) {
        let mut delete = entry("deleteOperator");
        delete["requestBody"] = input(json!({"type":"object","required":["username","revision"],
                "properties":{"username":{"type":"string"},"revision":{"type":"integer"}}}));
        paths["/admin/v1/operators/delete"]["post"] = delete;
    }
    if user.root {
        let mut edit = entry("setOperatorPermissions");
        edit["requestBody"] = input(
            json!({"type":"object","required":["username","operations","revision"],
            "properties":{"username":{"type":"string"},"operations":permissions,"revision":{"type":"integer"}}}),
        );
        paths["/admin/v1/operators/permissions"]["post"] = edit;
    }
    for (name, op) in registry::all().filter(|(n, _)| user.can(n)) {
        let mut operation = entry(name);
        operation["summary"] = json!(op.description);
        operation["x-realm-availability"] = json!(op.availability);
        let method = if op.handler.method() == "POST" {
            operation["requestBody"] = input(input_for(op, user));
            if op.versioned {
                operation["parameters"] = json!([{"name":"If-Match","in":"header","required":false,"schema":{"type":"string"}}]);
                operation["responses"]["412"] = operation["responses"]["default"].clone();
            }
            "post"
        } else {
            let schema = &op.input;
            let required = schema["required"].as_array();
            let parameters: Vec<_> = schema["properties"].as_object().into_iter().flatten().map(|(key, v)| {
                json!({"name":key,"in":"query","required":required.is_some_and(|r| r.iter().any(|n| n.as_str() == Some(key))),"schema":v})
            }).collect();
            if !parameters.is_empty() {
                operation["parameters"] = json!(parameters);
            }
            if op.versioned {
                operation["responses"]["200"]["headers"] = json!({"ETag":{"description":"Current configuration revision","schema":{"type":"string"}}});
            }
            "get"
        };
        if matches!(name, "mail.send" | "codes.issue") {
            operation["x-max-input-bytes"] = json!(super::REWARD_BODY);
        }
        paths[format!("/admin/v1/operations/{name}")][method] = operation;
    }
    json!({"openapi":"3.1.0","info":{"title":"OverField native Manager","version":"1.0"},"paths":paths,
        "security":[{"bearerAuth":[]},{"cookieAuth":[]}],
        "components":{"securitySchemes":{"bearerAuth":{"type":"http","scheme":"bearer"},"cookieAuth":{"type":"apiKey","in":"cookie","name":cookie_name}},
            "schemas":{"Result":{"type":"object","required":["apiVersion","ok","result"],"properties":{"apiVersion":{"const":super::VERSION},"ok":{"const":true},"result":{}}},
            "Error":{"type":"object","required":["apiVersion","ok","error"],"properties":{"apiVersion":{"const":super::VERSION},"ok":{"const":false},
                "error":{"type":"object","required":["code","message"],"properties":{"code":{"type":"string"},"message":{"type":"string"}}}}}}}})
}

pub(super) fn schema(user: &Principal) -> Value {
    let mut ops = json!({});
    for (name, op) in registry::all().filter(|(n, _)| user.can(n)) {
        ops[name] = json!({"availability":op.availability,"description":op.description,"readOnly":op.handler.method()=="GET","inputSchema":input_for(op, user)});
        if matches!(name, "mail.send" | "codes.issue") {
            ops[name]["maxInputBytes"] = json!(super::REWARD_BODY);
        }
    }
    json!({"operations":ops,"maxInputBytes":MAX_BODY})
}
