//! Shared reminder-job support (#567, D36): state persistence, absolute-link
//! validation, org resolution, and the audit/bulk-mail handles every reminder
//! job needs. The three jobs keep their own selection rules; these are the
//! parts that had already drifted.

use std::collections::HashMap;
use std::path::Path;

use crate::audit::AuditLog;
use crate::bulk_mail::BulkMailGuard;
use crate::domain::OrgProfile;
use crate::pdf::Org;
use crate::store::Store;

/// A configured public base URL, or None when it is absent, relative, or not
/// HTTP(S). Trailing slashes are dropped so links concatenate predictably.
pub fn absolute_base(raw: Option<&str>) -> Option<String> {
    let base = raw?.trim().trim_end_matches('/');
    let rest = base
        .strip_prefix("http://")
        .or_else(|| base.strip_prefix("https://"))?;
    if rest.is_empty() || rest.starts_with('/') || rest.chars().any(char::is_whitespace) {
        return None;
    }
    Some(base.to_string())
}

/// Load a JSON string map, treating a missing/corrupt file as empty. Writes are
/// the place where corruption is made visible; reads keep the last known good
/// state as empty rather than failing a daily job.
pub fn load_state(path: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Persist a JSON string map through the durable atomic helper. A serialization
/// or write failure is logged and returns false; the caller keeps its in-memory
/// view and the next tick retries.
pub fn save_state(path: &Path, label: &str, state: &HashMap<String, String>) -> bool {
    save_state_with(path, label, state, true)
}

/// Compact variant for states that were already stored as compact JSON before
/// the toolkit (invoice reminders); it keeps the on-disk shape unchanged.
pub fn save_state_compact(path: &Path, label: &str, state: &HashMap<String, String>) -> bool {
    save_state_with(path, label, state, false)
}

fn save_state_with(
    path: &Path,
    label: &str,
    state: &HashMap<String, String>,
    pretty: bool,
) -> bool {
    let json = match if pretty {
        serde_json::to_vec_pretty(state)
    } else {
        serde_json::to_vec(state)
    } {
        Ok(json) => json,
        Err(err) => {
            tracing::error!(error = %err, label, "reminder state encode failed");
            return false;
        }
    };
    if let Err(err) = crate::state_file::write_atomic(path, &json) {
        tracing::error!(error = %err, label, path = %path.display(), "reminder state write failed");
        return false;
    }
    true
}

pub fn org(store: &Store, fallback_org_name: &str) -> Org {
    let profile = store
        .read_json_rel::<OrgProfile>("org_profile.json")
        .ok()
        .flatten()
        .unwrap_or_default();
    Org::resolve(&profile, fallback_org_name)
}

/// The common send-side handles: the org profile's sender identity, the audit
/// log, and the shared bulk-mail budget/cooldown/dry-run guard.
pub struct SendContext {
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub audit: AuditLog,
    pub guard: BulkMailGuard,
}

pub fn send_context(store: &Store) -> SendContext {
    let (from_name, reply_to) = crate::email_reminders::sender_opt(store);
    SendContext {
        from_name,
        reply_to,
        audit: AuditLog::new(store.root()),
        guard: BulkMailGuard::new(store.root()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_base_accepts_http_and_rejects_relative_or_other_schemes() {
        assert_eq!(
            absolute_base(Some(" https://time.example.test/ ")),
            Some("https://time.example.test".into())
        );
        assert_eq!(
            absolute_base(Some("http://time.example.test/base/")),
            Some("http://time.example.test/base".into())
        );
        assert_eq!(absolute_base(Some("ftp://time.example.test")), None);
        assert_eq!(absolute_base(Some("/timesheets/day")), None);
        assert_eq!(absolute_base(Some("https://")), None);
        assert_eq!(absolute_base(None), None);
    }

    #[test]
    fn state_round_trips_through_the_atomic_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reminders.json");
        let mut state = HashMap::new();
        state.insert("alice".to_string(), "2026-10-01".to_string());
        assert!(save_state(&path, "test", &state));
        assert_eq!(load_state(&path), state);
        assert!(!path.with_extension("json.tmp").exists());
    }
}
