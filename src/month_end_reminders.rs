//! Month-end reminder for admins (#554).
//! On the last Monday-Friday of the month, at `reminder_hour` server-local, email
//! every active admin to close the month. One email per admin per month; opt-in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::auth::Role;
use crate::domain::OrgProfile;
use crate::email::{EmailMessage, EmailSender, render_month_end_reminder};
use crate::scheduler::Job;
use crate::store::Store;
use crate::time::*;

pub struct MonthEndReminderJob {
    store: Arc<Store>,
    sender: Arc<dyn EmailSender>,
    state_path: PathBuf,
    fallback_org_name: String,
}

impl MonthEndReminderJob {
    pub fn new(
        store: Arc<Store>,
        sender: Arc<dyn EmailSender>,
        root: &Path,
        fallback_org_name: String,
    ) -> Self {
        Self {
            store,
            sender,
            state_path: root.join("month_end_reminders.json"),
            fallback_org_name,
        }
    }

    fn load_state(&self) -> HashMap<String, String> {
        std::fs::read_to_string(&self.state_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, state: &HashMap<String, String>) {
        let tmp = self.state_path.with_extension("json.tmp");
        let json = match serde_json::to_string_pretty(state) {
            Ok(json) => json,
            Err(e) => {
                tracing::error!(error = %e, "month-end reminders: failed to encode state");
                return;
            }
        };
        if let Err(e) = std::fs::write(&tmp, json) {
            tracing::error!(error = %e, "month-end reminders: failed to write state");
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, &self.state_path) {
            tracing::error!(error = %e, "month-end reminders: failed to commit state");
        }
    }

    fn org(&self) -> crate::pdf::Org {
        let profile = self
            .store
            .read_json_rel::<OrgProfile>("org_profile.json")
            .ok()
            .flatten()
            .unwrap_or_default();
        crate::pdf::Org::resolve(&profile, &self.fallback_org_name)
    }
}

impl Job for MonthEndReminderJob {
    fn name(&self) -> &'static str {
        "month-end-reminders"
    }

    fn interval_secs(&self) -> i64 {
        3600
    }

    fn run(&self, now: Timestamp) {
        let cfg = match crate::appconfig::AppConfig::load(self.store.root()) {
            Ok(cfg) => cfg,
            Err(e) => {
                tracing::error!(error = %e, "month-end reminders: failed to load config");
                return;
            }
        };

        if !cfg.get_bool(
            "month_end_reminders_enabled",
            &crate::appconfig::process_env,
        ) {
            return;
        }

        let Some(base) = cfg
            .get_optional_str("public_url", &crate::appconfig::process_env)
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
        else {
            tracing::warn!("month-end reminders: public_url is not configured");
            return;
        };
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            tracing::warn!(public_url = %base, "month-end reminders: public_url is not absolute");
            return;
        }

        let reminder_hour = cfg.get_int("reminder_hour", &crate::appconfig::process_env);

        let local = now.to_zoned_datetime(TimeZone::system());
        let today = local.date();
        let now_hour = local.hour() as i64;

        // First hourly tick in the six hours after the configured hour; a
        // restart much later does not send a late-night reminder.
        if now_hour < reminder_hour || now_hour >= reminder_hour.saturating_add(6) {
            return;
        }

        if crate::time::last_weekday_of_month(today.year(), today.month()) != Some(today) {
            return;
        }

        let month = today.strftime("%Y-%m").to_string();
        let label = today.strftime("%B %Y").to_string();

        let users = match self.store.list_users() {
            Ok(users) => users,
            Err(e) => {
                tracing::error!(error = %e, "month-end reminders: failed to list users");
                return;
            }
        };
        let org = self.org();
        let (from_name, reply_to) = crate::email_reminders::sender_opt(&self.store);
        let audit = crate::audit::AuditLog::new(self.store.root());
        let mut state = self.load_state();
        let mut changed = false;

        let guard = crate::bulk_mail::BulkMailGuard::new(self.store.root());
        for user in users {
            if !(user.active && user.role == Role::Admin && !user.email.trim().is_empty()) {
                continue;
            }
            let key = user.id.to_string();
            if state.get(&key) == Some(&month) {
                continue;
            }
            let name = user.name.split_whitespace().next().unwrap_or(&user.name);
            let url = format!("{base}/invoices");
            let text = render_month_end_reminder(name, &label, &org.name, &url);
            let msg = EmailMessage {
                to: vec![user.email.trim().to_string()],
                subject: "Month end: close the books".into(),
                text,
                html: None,
                attachments: vec![],
                from_name: from_name.clone(),
                reply_to: reply_to.clone(),
            };
            // One attempt per admin per month: a failure is audited and is not
            // retried every hour for the rest of the day.
            match guard.deliver(&cfg, self.sender.as_ref(), &msg, "month_end", now) {
                Ok(crate::bulk_mail::BulkOutcome::Sent) => {
                    state.insert(key, month.clone());
                    changed = true;
                    audit.record("month_end_reminder_sent", &user.email, now);
                }
                Ok(_) => {}
                Err(e) => {
                    state.insert(key, month.clone());
                    changed = true;
                    tracing::error!(error = %e, "month-end reminders: send failed");
                    audit.record("month_end_reminder_failed", &user.email, now);
                }
            }
        }

        if changed {
            self.save_state(&state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::RecordingEmailSender;
    use std::sync::Arc;

    fn user(email: &str, role: Role) -> crate::auth::User {
        crate::auth::User {
            id: uuid::Uuid::new_v4(),
            name: "Emanuele Ciurleo".into(),
            email: email.into(),
            role,
            active: true,
            default_rate_minor: 0,
            cost_rate_minor: 0,
            password_hash: "x".into(),
            created_at: Timestamp::now(),
            session_version: 0,
        }
    }

    #[test]
    fn sends_once_to_admins_on_the_last_working_day() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let admin = user("admin@example.test", Role::Admin);
        let member = user("member@example.test", Role::Member);
        store.put_user(&admin).unwrap();
        store.put_user(&member).unwrap();
        std::fs::write(
            store.root().join("config.json"),
            r#"{"public_url":"https://time.example.test","reminder_hour":12,"month_end_reminders_enabled":true}"#,
        ).unwrap();
        let recorder = Arc::new(RecordingEmailSender::default());
        let job = MonthEndReminderJob::new(
            store.clone(),
            recorder.clone(),
            store.root(),
            "TatuTime".into(),
        );
        // Friday 30 October 2026 is the last Monday-Friday of the month.
        let now = CivilDate::new(2026, 10, 30)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        job.run(now);
        let sent = recorder.messages();
        assert_eq!(sent.len(), 1, "one admin, no member");
        assert_eq!(sent[0].to, vec!["admin@example.test".to_string()]);
        assert_eq!(sent[0].subject, "Month end: close the books");
        assert!(sent[0].text.contains("October 2026"));
        assert!(
            sent[0]
                .text
                .contains("Open invoices: https://time.example.test/invoices")
        );
        job.run(now);
        assert_eq!(recorder.messages().len(), 1, "one per admin per month");
    }

    #[test]
    fn is_off_by_default_and_does_nothing_on_other_days() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let admin = user("admin@example.test", Role::Admin);
        store.put_user(&admin).unwrap();
        let recorder = Arc::new(RecordingEmailSender::default());
        let job = MonthEndReminderJob::new(
            store.clone(),
            recorder.clone(),
            store.root(),
            "TatuTime".into(),
        );
        let last = CivilDate::new(2026, 10, 30)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        job.run(last); // no config: off
        assert!(recorder.messages().is_empty());

        std::fs::write(
            store.root().join("config.json"),
            r#"{"public_url":"https://time.example.test","reminder_hour":12,"month_end_reminders_enabled":true}"#,
        ).unwrap();
        let day_before = CivilDate::new(2026, 10, 29)
            .unwrap()
            .at(12, 0, 0, 0)
            .to_zoned_datetime(TimeZone::system())
            .unwrap()
            .timestamp();
        job.run(day_before);
        assert!(recorder.messages().is_empty(), "not the last working day");
    }
}
