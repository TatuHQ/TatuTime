//! Library surface: everything `main.rs` wires up, exposed so integration
//! tests can build the router against a temp data dir without spawning a
//! process.

use rust_embed::RustEmbed;

pub mod accounting;
pub mod api;
pub mod appconfig;
mod assets;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod budgets;
pub mod buildinfo;
pub mod bulk_mail;
pub mod calendar;
pub mod calendar_oauth;
pub mod clock;
pub mod domain;
pub mod email;
pub mod email_reminders;
pub mod error;
pub mod fx;
pub mod harvest;
pub mod harvest_invoices;
pub mod lock;
pub mod month_end_reminders;
pub mod mutex_ext;
pub mod pdf;
pub mod providers;
pub mod ratelimit;
pub mod recurring;
pub mod reminder_support;
pub mod reminders;
pub mod report;
pub mod retainer;
pub mod revoke;
mod router;
pub mod scheduler;
pub mod sso;
pub mod state_file;
pub mod store;
pub mod template;
mod time;
pub mod timesheet_reminders;
pub mod vault;

pub use assets::spawn_web_watcher;
pub(crate) use assets::{dev_reload, dev_reload_script, docs, openapi, static_assets};
pub use router::build_router;

#[derive(RustEmbed)]
#[folder = "web/"]
struct Assets;

const OPENAPI: &str = include_str!("../openapi.json");

/// Lowercase hex encoding of `bytes` in one pre-sized allocation, instead of a
/// `format!("{b:02x}")` + `String` per byte (#256) — the ETag/hash path can
/// touch multi-MB PDFs.
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// The mounting tier a route lives under, mirroring the `meta` / `public` /
/// `protected` / `admin` sub-routers assembled in [`build_router`].
///
/// `Open` covers the root meta routes (`/healthz`, `/openapi.json`, `/docs`) and
/// the `public` sub-router (no auth middleware); a request without a session is
/// answered by the method router (405 on a method it does not serve).
/// `Member` and `Admin` are the `protected`/`admin` sub-routers, whose
/// `route_layer` guard answers 401 before method routing when no session cookie
/// is present.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Open,
    Member,
    Admin,
}

/// Canonical `(method, path, tier)` registry of every route the mounted router
/// serves — the machine-readable shadow of [`build_router`], which is written by
/// hand and is not introspectable (axum exposes no route listing). It is the
/// single source of truth for the `(method, path)` surface: the
/// `router_routes_match_openapi_bidirectionally`/`contract_declares_producible_status_and_security`
/// contract tests diff it against `openapi.json` in both directions and, by
/// dispatching a `TRACE` probe per entry against the live router, assert it
/// still equals `build_router` (a removed/renamed/re-tiered route makes the
/// probe fail). Keep it in lockstep with [`build_router`]: update it whenever a
/// route is added, removed, renamed or moved between tiers (#253).
pub const API_ROUTES: &[(&str, &str, Tier)] = &[
    // ---- root meta + the `public` sub-router (Tier::Open) ----
    ("GET", "/healthz", Tier::Open),
    ("GET", "/openapi.json", Tier::Open),
    ("GET", "/docs", Tier::Open),
    ("POST", "/api/auth/bootstrap", Tier::Open),
    ("POST", "/api/auth/login", Tier::Open),
    ("POST", "/api/auth/logout", Tier::Open),
    ("GET", "/api/auth/status", Tier::Open),
    ("GET", "/api/auth/me", Tier::Open),
    ("GET", "/api/auth/sso/providers", Tier::Open),
    ("POST", "/api/auth/sso/assertion", Tier::Open),
    // ---- the `protected` sub-router (Tier::Member) ----
    ("GET", "/api/me/reminders", Tier::Member),
    ("PUT", "/api/me/reminders", Tier::Member),
    ("GET", "/api/customers", Tier::Member),
    ("POST", "/api/customers", Tier::Member),
    ("GET", "/api/customers/{id}", Tier::Member),
    ("PUT", "/api/customers/{id}", Tier::Member),
    ("DELETE", "/api/customers/{id}", Tier::Member),
    ("GET", "/api/customers/{cid}/projects", Tier::Member),
    ("POST", "/api/customers/{cid}/projects", Tier::Member),
    ("GET", "/api/customers/{cid}/projects/{code}", Tier::Member),
    ("PUT", "/api/customers/{cid}/projects/{code}", Tier::Member),
    (
        "DELETE",
        "/api/customers/{cid}/projects/{code}",
        Tier::Member,
    ),
    (
        "GET",
        "/api/customers/{cid}/projects/{pcode}/tasks",
        Tier::Member,
    ),
    (
        "POST",
        "/api/customers/{cid}/projects/{pcode}/tasks",
        Tier::Member,
    ),
    (
        "GET",
        "/api/customers/{cid}/projects/{pcode}/tasks/{code}",
        Tier::Member,
    ),
    (
        "PUT",
        "/api/customers/{cid}/projects/{pcode}/tasks/{code}",
        Tier::Member,
    ),
    (
        "DELETE",
        "/api/customers/{cid}/projects/{pcode}/tasks/{code}",
        Tier::Member,
    ),
    ("GET", "/api/entries", Tier::Member),
    ("POST", "/api/entries", Tier::Member),
    ("GET", "/api/entries/{id}", Tier::Member),
    ("PUT", "/api/entries/{id}", Tier::Member),
    ("DELETE", "/api/entries/{id}", Tier::Member),
    ("GET", "/api/reports/summary", Tier::Member),
    ("GET", "/api/reports/monthly", Tier::Member),
    ("GET", "/api/reports/unbilled", Tier::Member),
    ("GET", "/api/reports/export.csv", Tier::Member),
    ("GET", "/api/categories", Tier::Member),
    ("POST", "/api/categories", Tier::Member),
    ("PUT", "/api/categories/{id}", Tier::Member),
    ("DELETE", "/api/categories/{id}", Tier::Member),
    ("GET", "/api/expenses", Tier::Member),
    ("POST", "/api/expenses", Tier::Member),
    ("GET", "/api/expenses/{id}", Tier::Member),
    ("PUT", "/api/expenses/{id}", Tier::Member),
    ("DELETE", "/api/expenses/{id}", Tier::Member),
    ("GET", "/api/fx", Tier::Member),
    ("GET", "/api/submissions", Tier::Member),
    ("POST", "/api/submissions", Tier::Member),
    ("POST", "/api/submissions/{id}/decision", Tier::Member),
    ("GET", "/api/claims", Tier::Member),
    ("POST", "/api/claims", Tier::Member),
    ("POST", "/api/claims/{id}/submit", Tier::Member),
    ("GET", "/api/timer", Tier::Member),
    ("POST", "/api/timer", Tier::Member),
    ("DELETE", "/api/timer", Tier::Member),
    ("POST", "/api/timer/stop", Tier::Member),
    ("GET", "/api/calendar/events", Tier::Member),
    ("GET", "/api/notifications", Tier::Member),
    ("POST", "/api/notifications/read", Tier::Member),
    // ---- the `admin` sub-router (Tier::Admin) ----
    ("GET", "/api/users", Tier::Admin),
    ("POST", "/api/users", Tier::Admin),
    ("PUT", "/api/users/{id}", Tier::Admin),
    ("DELETE", "/api/users/{id}", Tier::Admin),
    ("PUT", "/api/users/{id}/password", Tier::Admin),
    ("GET", "/api/audit", Tier::Admin),
    ("GET", "/api/retainers", Tier::Admin),
    ("POST", "/api/retainers", Tier::Admin),
    ("GET", "/api/retainers/{id}", Tier::Admin),
    ("POST", "/api/retainers/{id}", Tier::Admin),
    ("POST", "/api/retainers/{id}/credit", Tier::Admin),
    ("POST", "/api/retainers/{id}/draw", Tier::Admin),
    ("GET", "/api/reports/profitability", Tier::Admin),
    ("GET", "/api/reports/projects", Tier::Admin),
    ("GET", "/api/reports/budgets", Tier::Admin),
    ("GET", "/api/reports/receivables", Tier::Admin),
    ("GET", "/api/invoices", Tier::Admin),
    ("POST", "/api/invoices", Tier::Admin),
    ("POST", "/api/invoices/manual", Tier::Admin),
    ("POST", "/api/invoices/preview", Tier::Admin),
    ("POST", "/api/invoices/preview/pdf", Tier::Admin),
    ("GET", "/api/invoices/{id}", Tier::Admin),
    ("PUT", "/api/invoices/{id}", Tier::Admin),
    ("DELETE", "/api/invoices/{id}", Tier::Admin),
    ("POST", "/api/invoices/{id}/issue", Tier::Admin),
    ("POST", "/api/invoices/{id}/revise", Tier::Admin),
    ("GET", "/api/invoices/{id}/pdf", Tier::Admin),
    ("GET", "/api/invoices/{id}/pdf/preview", Tier::Admin),
    ("POST", "/api/invoices/{id}/pay", Tier::Admin),
    ("POST", "/api/invoices/{id}/write-off", Tier::Admin),
    ("POST", "/api/invoices/{id}/email", Tier::Admin),
    ("POST", "/api/invoices/{id}/email-copy", Tier::Admin),
    ("POST", "/api/invoices/{id}/sync", Tier::Admin),
    ("GET", "/api/sync/accounting", Tier::Admin),
    ("GET", "/api/admin/imports/harvest", Tier::Admin),
    ("POST", "/api/admin/imports/harvest", Tier::Admin),
    ("GET", "/api/admin/imports/harvest/{id}", Tier::Admin),
    ("DELETE", "/api/admin/imports/harvest/{id}", Tier::Admin),
    (
        "GET",
        "/api/admin/imports/harvest/{id}/files/{kind}",
        Tier::Admin,
    ),
    (
        "PUT",
        "/api/admin/imports/harvest/{id}/files/{kind}",
        Tier::Admin,
    ),
    ("PUT", "/api/admin/imports/harvest/{id}/review", Tier::Admin),
    (
        "POST",
        "/api/admin/imports/harvest/{id}/preview",
        Tier::Admin,
    ),
    ("GET", "/api/admin/imports/harvest/{id}/rows", Tier::Admin),
    (
        "POST",
        "/api/admin/imports/harvest/{id}/commit",
        Tier::Admin,
    ),
    (
        "GET",
        "/api/admin/imports/harvest/{id}/invoices/{sha}/pdf",
        Tier::Admin,
    ),
    ("GET", "/api/admin/invoice-template", Tier::Admin),
    ("PUT", "/api/admin/invoice-template", Tier::Admin),
    ("POST", "/api/admin/invoice-template/preview", Tier::Admin),
    ("GET", "/api/admin/org", Tier::Admin),
    ("PUT", "/api/admin/org", Tier::Admin),
    ("GET", "/api/admin/item-types", Tier::Admin),
    ("POST", "/api/admin/item-types", Tier::Admin),
    ("PUT", "/api/admin/item-types/{id}", Tier::Admin),
    ("DELETE", "/api/admin/item-types/{id}", Tier::Admin),
    ("GET", "/api/invoices/{id}/document", Tier::Admin),
    ("GET", "/api/invoices/{id}/receipts", Tier::Admin),
    ("GET", "/api/invoices/{id}/timeline", Tier::Admin),
    ("POST", "/api/invoices/{id}/sent", Tier::Admin),
    ("GET", "/api/invoices/summary", Tier::Admin),
    ("GET", "/api/invoices/report", Tier::Admin),
    ("GET", "/api/invoices/export.csv", Tier::Admin),
    ("POST", "/api/claims/{id}/decision", Tier::Admin),
    ("GET", "/api/admin/config", Tier::Admin),
    ("PUT", "/api/admin/config", Tier::Admin),
    ("GET", "/api/admin/backup", Tier::Admin),
    ("PUT", "/api/admin/backup", Tier::Admin),
    ("POST", "/api/admin/backup/run", Tier::Admin),
    ("GET", "/api/admin/email", Tier::Admin),
    ("PUT", "/api/admin/email", Tier::Admin),
    ("POST", "/api/admin/email/test", Tier::Admin),
    ("GET", "/api/admin/vault", Tier::Admin),
    ("POST", "/api/admin/vault/enable", Tier::Admin),
    ("POST", "/api/admin/vault/disable", Tier::Admin),
    ("POST", "/api/admin/vault/regenerate", Tier::Admin),
    ("GET", "/api/admin/secrets", Tier::Admin),
    ("PUT", "/api/admin/secrets/{key}", Tier::Admin),
    ("DELETE", "/api/admin/secrets/{key}", Tier::Admin),
    ("GET", "/api/schedules", Tier::Admin),
    ("POST", "/api/schedules", Tier::Admin),
    ("DELETE", "/api/schedules/{id}", Tier::Admin),
    ("PUT", "/api/schedules/{id}", Tier::Admin),
    ("GET", "/api/calendar/oauth/start", Tier::Admin),
    ("GET", "/api/calendar/oauth/callback", Tier::Admin),
];

/// Why the single-instance guard could not be taken. [`ServerLockError::Held`]
/// means another tatu-time instance holds `.server.lock`; [`ServerLockError::Io`]
/// means the lock file could not be opened or locked for some other reason
/// (permissions, read-only filesystem). Callers that must tell the two apart —
/// the backup restore refusal, #613 — use [`acquire_server_lock_typed`].
#[derive(Debug, thiserror::Error)]
pub enum ServerLockError {
    #[error(
        "another tatu-time instance is running against this data dir \
         (stale .server.lock?) — refusing to start a second scheduler"
    )]
    Held,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Single-instance guard (review B6): take an exclusive advisory lock on
/// `<root>/.server.lock`. A second server against the same data dir would
/// diverge on cached vault/revocation state and fire every scheduler job
/// twice, so the caller holds the returned handle for the process lifetime —
/// dropping it releases the lock. Extracted verbatim from `main` so the guard
/// is unit-testable (#262; no behaviour change).
pub fn acquire_server_lock(root: &std::path::Path) -> Result<std::fs::File, String> {
    acquire_server_lock_typed(root).map_err(|e| e.to_string())
}

/// The same guard as [`acquire_server_lock`] with the failure reason typed:
/// contention (`Held`) is distinguished from any other I/O failure (`Io`).
/// `try_lock_exclusive` reports contention as `WouldBlock`; any other error is
/// a genuine I/O failure and must not be reported as "server running" (#613
/// review — a read-only data dir used to look like a live server).
pub fn acquire_server_lock_typed(root: &std::path::Path) -> Result<std::fs::File, ServerLockError> {
    use fs2::FileExt;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(root.join(".server.lock"))?;
    match f.try_lock_exclusive() {
        Ok(()) => Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(ServerLockError::Held),
        Err(e) => Err(ServerLockError::Io(e)),
    }
}

/// The GUI's bookmarkable page routes. Each maps to the same single-page
/// shell; the client router reads `location.pathname` and selects the matching
/// tab/segment/panel. Matched case-insensitively with any trailing slash
/// ignored.
///
/// This is the server half of a pair: the client mirror is `TAB_ROUTES` /
/// `KNOWN_ROUTES` in `web/js/route.js`, and
/// `tests::route_parity::gui_routes_match_spa_allowlist` fails the build if the
/// two lists drift (#264). `""`, `/timesheets`, `/reports` and `/settings` are
/// server-only entry points the client canonicalises to a concrete view.
const SPA_ROUTES: &[&str] = &[
    "",
    "/timesheets",
    "/timesheets/day",
    "/timesheets/week",
    "/timesheets/calendar",
    "/customers",
    "/projects",
    "/tasks",
    "/invoices",
    "/expenses",
    "/approvals",
    "/reports",
    "/reports/time-by-month",
    "/reports/unbilled",
    "/reports/receivables",
    "/reports/projects",
    "/reports/profitability",
    "/reports/budgets",
    "/reports/invoices",
    "/settings",
    "/settings/users",
    "/settings/import",
    "/settings/company",
    "/settings/backup",
    "/settings/invoice-template",
    "/settings/catalog",
    "/settings/expenses",
    "/settings/email",
    "/settings/security",
];

/// GUI page routes with a dynamic tail. `#624` added `/invoices/<uuid>`: the
/// invoice detail sub-page serves the same shell as `/invoices`, and the client
/// router parses the id out of `location.pathname`. The client mirror is
/// `DYNAMIC_ROUTES` in `web/js/route.js`; `tests::route_parity` keeps the two
/// in step.
const SPA_PREFIXES: &[&str] = &["/invoices/"];

fn spa_page(path: &str) -> bool {
    let p = path.trim_end_matches('/').to_ascii_lowercase();
    SPA_ROUTES.contains(&p.as_str())
        || SPA_PREFIXES
            .iter()
            .any(|prefix| p.starts_with(prefix) && p.len() > prefix.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #264: pin the GUI route table to the server allowlist so the two can
    /// never drift apart silently. `web/js/route.js`'s `TAB_ROUTES` values name
    /// every view; `""`, `/timesheets` and `/settings` are the server-only
    /// aliases the client router canonicalises (`normaliseRoute`). #624 adds
    /// the dynamic `/invoices/:id` route, mirrored by `DYNAMIC_ROUTES` on the
    /// client and the `/invoices/` prefix rule on the server.
    mod route_parity {
        use super::{SPA_PREFIXES, SPA_ROUTES};

        /// Pull every '/'-prefixed single-quoted literal out of a JS source
        /// block. Deliberately dumb text scraping: it has no JS parser to skew
        /// and fails loudly on any edit.
        fn quoted_route_literals(block: &str) -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            let bytes = block.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'\'' => {
                        let Some(rel) = block[i + 1..].find('\'') else {
                            i += 1;
                            continue;
                        };
                        let lit = &block[i + 1..i + 1 + rel];
                        if lit.starts_with('/') {
                            out.push(lit.to_string());
                        }
                        i += 1 + rel + 1;
                    }
                    _ => i += 1,
                }
            }
            out
        }

        #[test]
        fn gui_routes_match_spa_allowlist() {
            const GUI: &str = include_str!("../web/js/route.js");
            let start = GUI
                .find("const TAB_ROUTES")
                .expect("TAB_ROUTES missing from web/js/route.js");
            let end = GUI[start..]
                .find("const KNOWN_ROUTES")
                .expect("KNOWN_ROUTES missing from web/js/route.js")
                + start;
            // Pull every '/'-prefixed single-quoted literal out of the
            // TAB_ROUTES object (the keys are bare tab ids, so only the route
            // values match).
            let mut from_js = quoted_route_literals(&GUI[start..end]);
            for alias in ["", "/timesheets", "/reports", "/settings"] {
                from_js.push(alias.to_string());
            }
            from_js.sort();
            from_js.dedup();

            let mut server: Vec<String> = SPA_ROUTES.iter().map(|s| s.to_string()).collect();
            server.sort();
            server.dedup();

            assert_eq!(
                from_js, server,
                "TAB_ROUTES (web/js/route.js) drifted from spa_page (src/lib.rs)"
            );

            // #624: the dynamic routes are their own list; each `/:prefix/:param`
            // pattern must have a matching `/prefix/` prefix rule in spa_page.
            let dyn_start = GUI
                .find("const DYNAMIC_ROUTES")
                .expect("DYNAMIC_ROUTES missing from web/js/route.js");
            let dyn_end = GUI[dyn_start..]
                .find(']')
                .expect("DYNAMIC_ROUTES closing ] missing")
                + dyn_start;
            let mut from_js_prefixes: Vec<String> = quoted_route_literals(&GUI[dyn_start..dyn_end])
                .into_iter()
                .map(|route| {
                    route
                        .split(':')
                        .next()
                        .expect("dynamic route must carry a :param")
                        .to_string()
                })
                .collect();
            from_js_prefixes.sort();
            from_js_prefixes.dedup();

            let mut server_prefixes: Vec<String> =
                SPA_PREFIXES.iter().map(|s| s.to_string()).collect();
            server_prefixes.sort();
            server_prefixes.dedup();

            assert_eq!(
                from_js_prefixes, server_prefixes,
                "DYNAMIC_ROUTES (web/js/route.js) drifted from spa_page (src/lib.rs)"
            );
        }
    }

    /// #624: the invoice detail sub-page serves the shell for any `/invoices/`
    /// tail, while `/invoices` itself stays exact and `/api` is never a shell.
    #[test]
    fn invoice_detail_prefix_serves_the_shell() {
        assert!(spa_page("/invoices/some-uuid"));
        assert!(spa_page("/invoices/ABC-123")); // case-insensitive
        assert!(spa_page("/invoices/some-uuid/")); // trailing slash ignored
        assert!(spa_page("/invoices")); // exact list route still works
        assert!(!spa_page("/invoicesx")); // not a prefix match
        assert!(!spa_page("/api/invoices/some-uuid")); // the API is never the shell
    }
}
