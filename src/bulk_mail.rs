//! send budget, a per-recipient cooldown across reminder kinds, and a dry-run
//! switch. The invoice, timesheet and month-end jobs route every message through
//! this guard so a bug or a misconfiguration cannot turn the SMTP relay into a
//! spam source.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use fs2::FileExt;

use crate::appconfig::AppConfig;
use crate::email::{EmailError, EmailMessage, EmailSender};
use crate::time::*;

/// What `deliver` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkOutcome {
    /// Sent and recorded against the budget.
    Sent,
    /// Rendered/logged, nothing sent, nothing recorded.
    DryRun,
    /// The recipient received another reminder within the cooldown.
    Cooldown,
    /// The day's send budget is exhausted.
    Budget,
}

pub struct BulkMailGuard {
    path: PathBuf,
    lock_path: PathBuf,
}

/// The last state this process wrote, per guard path. A failed disk write must
/// not silently reset the budget/cooldown for the next send in the same process.
fn memory() -> &'static Mutex<HashMap<PathBuf, BulkState>> {
    static MEMORY: OnceLock<Mutex<HashMap<PathBuf, BulkState>>> = OnceLock::new();
    MEMORY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct BulkState {
    /// Server-local date (`YYYY-MM-DD`) this counter belongs to.
    #[serde(default)]
    date: String,
    #[serde(default)]
    count: u64,
    /// Lower-cased recipient address -> unix seconds of the last bulk send.
    #[serde(default)]
    recipients: HashMap<String, i64>,
}

impl BulkMailGuard {
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join("bulk_mail.json"),
            lock_path: root.join("bulk_mail.lock"),
        }
    }

    /// Serialise load-through-save across jobs and processes. The scheduler is
    /// sequential, but a second writer must never race the budget.
    fn acquire(&self) -> Result<File, EmailError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock_path)
            .map_err(|e| EmailError::Transport(format!("bulk mail lock: {e}")))?;
        for _ in 0..100 {
            if file.try_lock_exclusive().is_ok() {
                return Ok(file);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Err(EmailError::Transport("bulk mail guard busy".into()))
    }

    fn load(&self) -> BulkState {
        match std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|raw| serde_json::from_str::<BulkState>(&raw).ok())
        {
            Some(state) => {
                memory()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(self.path.clone(), state.clone());
                state
            }
            None => memory()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&self.path)
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn save(&self, state: &BulkState) {
        memory()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.path.clone(), state.clone());
        let tmp = self.path.with_extension("json.tmp");
        match serde_json::to_string_pretty(state) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&tmp, json) {
                    tracing::error!(error = %e, "bulk mail: could not write state file");
                    return;
                }
                if let Err(e) = std::fs::rename(&tmp, &self.path) {
                    tracing::error!(error = %e, "bulk mail: could not move state file into place");
                }
            }
            Err(e) => {
                tracing::error!(error = %e, "bulk mail: could not serialise state");
            }
        }
    }

    pub fn deliver(
        &self,
        cfg: &AppConfig,
        sender: &dyn EmailSender,
        msg: &EmailMessage,
        kind: &str,
        now: Timestamp,
    ) -> Result<BulkOutcome, EmailError> {
        let recipients: Vec<String> = msg
            .to
            .iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| !a.is_empty())
            .collect();
        if recipients.is_empty() {
            return Err(EmailError::Recipient);
        }
        let _lock = self.acquire()?;
        let today = now
            .to_zoned_datetime(TimeZone::system())
            .date()
            .strftime("%Y-%m-%d")
            .to_string();
        let cooldown_hours = cfg
            .get_int("bulk_mail_cooldown_hours", &crate::appconfig::process_env)
            .max(0);
        let cooldown_secs = cooldown_hours.saturating_mul(3600);
        let now_s = now.as_second();
        let mut state = self.load();
        if state.date != today {
            // A new day resets the daily counter, not the cooldown: keeping the
            // per-recipient map is what stops a 23:00 reminder being followed by
            // one at 00:01.
            state.date = today.clone();
            state.count = 0;
        }
        if cooldown_secs > 0 {
            state
                .recipients
                .retain(|_, last| now_s.saturating_sub(*last) < cooldown_secs);
        } else {
            state.recipients.clear();
        }
        if cooldown_secs > 0
            && recipients.iter().any(|r| {
                state
                    .recipients
                    .get(r)
                    .is_some_and(|last| now_s.saturating_sub(*last) < cooldown_secs)
            })
        {
            tracing::debug!(kind, "bulk mail: recipient in cooldown");
            return Ok(BulkOutcome::Cooldown);
        }
        let limit = cfg
            .get_int("bulk_mail_daily_limit", &crate::appconfig::process_env)
            .max(1) as u64;
        let sending = recipients.len() as u64;
        if state.count.saturating_add(sending) > limit {
            tracing::warn!(kind, limit, "bulk mail: daily budget exhausted");
            return Ok(BulkOutcome::Budget);
        }
        if cfg.get_bool("bulk_mail_dry_run", &crate::appconfig::process_env) {
            tracing::info!(
                kind,
                to = ?recipients,
                subject = %msg.subject,
                "bulk mail: dry-run, not sent"
            );
            return Ok(BulkOutcome::DryRun);
        }
        sender.send(msg)?;
        state.count += sending;
        for r in &recipients {
            state.recipients.insert(r.clone(), now_s);
        }
        self.save(&state);
        Ok(BulkOutcome::Sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::{EmailMessage, RecordingEmailSender};
    use std::sync::Arc;

    fn config(root: &Path, extra: &str) -> AppConfig {
        std::fs::write(
            root.join("config.json"),
            format!(r#"{{"public_url":"https://time.example.test"{extra}}}"#),
        )
        .unwrap();
        AppConfig::load(root).unwrap()
    }

    fn msg(to: &str) -> EmailMessage {
        EmailMessage {
            to: vec![to.to_string()],
            subject: "It's time to track time".into(),
            text: "body".into(),
            html: None,
            attachments: vec![],
            from_name: None,
            reply_to: None,
        }
    }

    fn now() -> Timestamp {
        CivilDate::new(2026, 12, 5)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp()
    }

    #[test]
    fn daily_budget_stops_further_sends() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("data");
        std::fs::create_dir_all(&store_root).unwrap();
        let cfg = config(
            &store_root,
            r#","bulk_mail_daily_limit":1,"bulk_mail_cooldown_hours":0"#,
        );
        let guard = BulkMailGuard::new(&store_root);
        let recorder = Arc::new(RecordingEmailSender::default());
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::Sent
        );
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("b@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::Budget
        );
        assert_eq!(recorder.messages().len(), 1);
    }

    #[test]
    fn cooldown_skips_the_same_recipient_across_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = config(
            &root,
            r#","bulk_mail_daily_limit":10,"bulk_mail_cooldown_hours":12"#,
        );
        let guard = BulkMailGuard::new(&root);
        let recorder = Arc::new(RecordingEmailSender::default());
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::Sent
        );
        assert_eq!(
            guard
                .deliver(&cfg, recorder.as_ref(), &msg("a@x.test"), "invoice", now())
                .unwrap(),
            BulkOutcome::Cooldown
        );
        assert_eq!(
            guard
                .deliver(&cfg, recorder.as_ref(), &msg("b@x.test"), "invoice", now())
                .unwrap(),
            BulkOutcome::Sent
        );
        assert_eq!(recorder.messages().len(), 2);
    }

    #[test]
    fn dry_run_sends_nothing_and_does_not_consume_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let dry = config(
            &root,
            r#","bulk_mail_daily_limit":1,"bulk_mail_cooldown_hours":0,"bulk_mail_dry_run":true"#,
        );
        let guard = BulkMailGuard::new(&root);
        let recorder = Arc::new(RecordingEmailSender::default());
        assert_eq!(
            guard
                .deliver(
                    &dry,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::DryRun
        );
        assert!(recorder.messages().is_empty());
        let live = config(
            &root,
            r#","bulk_mail_daily_limit":1,"bulk_mail_cooldown_hours":0,"bulk_mail_dry_run":false"#,
        );
        assert_eq!(
            guard
                .deliver(
                    &live,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::Sent
        );
    }

    #[test]
    fn cooldown_survives_midnight() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = config(
            &root,
            r#","bulk_mail_daily_limit":10,"bulk_mail_cooldown_hours":12"#,
        );
        let guard = BulkMailGuard::new(&root);
        let recorder = Arc::new(RecordingEmailSender::default());
        let late = CivilDate::new(2026, 12, 4)
            .unwrap()
            .at(23, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        let just_after = CivilDate::new(2026, 12, 5)
            .unwrap()
            .at(0, 30, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        let next_afternoon = CivilDate::new(2026, 12, 5)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        assert_eq!(
            guard
                .deliver(&cfg, recorder.as_ref(), &msg("a@x.test"), "timesheet", late)
                .unwrap(),
            BulkOutcome::Sent
        );
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    just_after
                )
                .unwrap(),
            BulkOutcome::Cooldown,
            "midnight must not reset the per-recipient cooldown"
        );
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    next_afternoon
                )
                .unwrap(),
            BulkOutcome::Sent,
            "13 hours later the cooldown has elapsed"
        );
    }

    #[test]
    fn the_budget_counts_each_recipient() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = config(
            &root,
            r#","bulk_mail_daily_limit":1,"bulk_mail_cooldown_hours":0"#,
        );
        let guard = BulkMailGuard::new(&root);
        let recorder = Arc::new(RecordingEmailSender::default());
        let mut two = msg("a@x.test");
        two.to.push("b@x.test".into());
        assert_eq!(
            guard
                .deliver(&cfg, recorder.as_ref(), &two, "timesheet", now())
                .unwrap(),
            BulkOutcome::Budget,
            "two recipients exceed a one-email budget"
        );
        assert!(recorder.messages().is_empty());
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    now()
                )
                .unwrap(),
            BulkOutcome::Sent
        );
    }

    #[test]
    fn a_new_day_resets_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let cfg = config(
            &root,
            r#","bulk_mail_daily_limit":1,"bulk_mail_cooldown_hours":0"#,
        );
        let guard = BulkMailGuard::new(&root);
        let recorder = Arc::new(RecordingEmailSender::default());
        let first = CivilDate::new(2026, 12, 5)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        let next = CivilDate::new(2026, 12, 6)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("a@x.test"),
                    "timesheet",
                    first
                )
                .unwrap(),
            BulkOutcome::Sent
        );
        assert_eq!(
            guard
                .deliver(
                    &cfg,
                    recorder.as_ref(),
                    &msg("b@x.test"),
                    "timesheet",
                    first
                )
                .unwrap(),
            BulkOutcome::Budget
        );
        assert_eq!(
            guard
                .deliver(&cfg, recorder.as_ref(), &msg("b@x.test"), "timesheet", next)
                .unwrap(),
            BulkOutcome::Sent
        );
    }
}
