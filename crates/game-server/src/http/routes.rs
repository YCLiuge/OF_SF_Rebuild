//! Public bootstrap and account surfaces have different HTTP verbs and trust boundaries.
use super::retail;
const ACCOUNTS: &[&str] = &[
    "challenge",
    "lookup",
    "check-nickname",
    "register",
    "login",
    "change-password",
    "bind",
    "launch",
    "mod-bind",
    "mod-revoke",
    "claim-gift",
    "import-preview",
    "import-apply",
    "import-undo",
    "prepare",
    "attach",
];
const GET: &[&str] = &[
    "/healthz",
    "/local/v1/region",
    "/private/gifts",
    "/of-contracts/v1/realm",
    "/of-contracts/v1/content",
];
const CONTENT: &[&str] = &[
    "/private/plaza",
    "/private/maintenance",
    "/private/resource-plan",
    "/private/resource-deltas/<release>",
    "/private/releases/<digest>",
    "/private/notice-images/<digest>",
    "/private-game/private/notice-images/<digest>",
    "/private/photos/<image>",
    "/private-game/photos/<image>",
    "/Resources/<build>/<file>",
    "/private-game/Resources/<build>/<file>",
];

pub(super) fn known_account(path: &str) -> bool {
    path.strip_prefix("/local/v1/accounts/")
        .is_some_and(|s| ACCOUNTS.contains(&s))
}
pub(crate) fn names() -> Vec<String> {
    let mut routes = Vec::new();
    for name in ACCOUNTS {
        routes.push(format!("POST /local/v1/accounts/{name}"));
    }
    for path in ["/local/v1/profiles", "/local/v1/sessions"] {
        routes.push(format!("POST {path}"));
    }
    for path in retail::ROUTES {
        routes.push(format!("POST {path}"));
        routes.push(format!("POST /private-game{path}"));
    }
    for path in GET {
        routes.push(format!("GET {path}"));
    }
    for path in CONTENT {
        for method in ["GET", "HEAD"] {
            routes.push(format!("{method} {path}"));
        }
    }
    routes.sort();
    routes
}
