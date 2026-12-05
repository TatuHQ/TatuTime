//! Per-user timesheet completion reminders (#552).
//! A hourly scheduler job emails each active user whose chosen schedule is due
//! and who has no entries in the period (today for daily, the current week for
//! weekly). Off by default per user; one email per user per day; links come
//! from the configured public_url.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::domain::{ReminderMode, ReminderWeekday};
use crate::email::{EmailMessage, EmailSender, render_timesheet_reminder};
use crate::scheduler::Job;
use crate::store::Store;
use crate::time::*;

pub struct TimesheetReminderJob {
    store: Arc<Store>,
    sender: Arc<dyn EmailSender>,
    state_path: PathBuf,
    fallback_org_name: String,
}

impl TimesheetReminderJob {
    pub fn new(
        store: Arc<Store>,
        sender: Arc<dyn EmailSender>,
        root: &Path,
        fallback_org_name: String,
    ) -> Self {
        Self {
            store,
            sender,
            state_path: root.join("timesheet_reminders.json"),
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
                tracing::error!(error = %e, "timesheet reminders: failed to encode state");
                return;
            }
        };
        if let Err(e) = std::fs::write(&tmp, json) {
            tracing::error!(
                error = %e,
                path = %tmp.display(),
                "timesheet reminders: failed to write state"
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, &self.state_path) {
            tracing::error!(
                error = %e,
                path = %self.state_path.display(),
                "timesheet reminders: failed to commit state"
            );
        }
    }

    fn org(&self) -> crate::pdf::Org {
        let profile = self
            .store
            .read_json_rel::<crate::domain::OrgProfile>("org_profile.json")
            .ok()
            .flatten()
            .unwrap_or_default();
        crate::pdf::Org::resolve(&profile, &self.fallback_org_name)
    }

    pub fn due(
        mode: ReminderMode,
        weekday: Option<ReminderWeekday>,
        today: Weekday,
        now_hour: i64,
        reminder_hour: i64,
    ) -> bool {
        if now_hour < reminder_hour {
            return false;
        }
        match mode {
            ReminderMode::Daily => matches!(
                today,
                Weekday::Monday
                    | Weekday::Tuesday
                    | Weekday::Wednesday
                    | Weekday::Thursday
                    | Weekday::Friday
            ),
            ReminderMode::Weekly => weekday == Some(ReminderWeekday::from_jiff(today)),
            ReminderMode::Off => false,
        }
    }
}

impl Job for TimesheetReminderJob {
    fn name(&self) -> &'static str {
        "timesheet-reminders"
    }

    fn interval_secs(&self) -> i64 {
        3600
    }

    fn run(&self, now: Timestamp) {
        let cfg = match crate::appconfig::AppConfig::load(self.store.root()) {
            Ok(cfg) => cfg,
            Err(e) => {
                tracing::error!(error = %e, "timesheet reminders: failed to load config");
                return;
            }
        };
        let Some(base) = cfg
            .get_optional_str("public_url", &crate::appconfig::process_env)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
        else {
            tracing::warn!("timesheet reminders: public_url is not set; skipping");
            return;
        };
        let reminder_hour = cfg.get_int("reminder_hour", &crate::appconfig::process_env);
        let local = now.to_zoned_datetime(TimeZone::system());
        let today = local.date();
        let now_hour = local.hour() as i64;
        let org = self.org();
        let (from_name, reply_to) = crate::email_reminders::sender_opt(&self.store);
        let audit = crate::audit::AuditLog::new(self.store.root());
        let guard = crate::bulk_mail::BulkMailGuard::new(self.store.root());
        let users = match self.store.list_users() {
            Ok(users) => users,
            Err(e) => {
                tracing::error!(error = %e, "timesheet reminders: failed to list users");
                return;
            }
        };
        let mut state = self.load_state();
        let mut changed = false;
        for user in users {
            if !user.active || user.email.trim().is_empty() {
                continue;
            }
            let prefs = match self.store.get_reminder_prefs(user.id) {
                Ok(prefs) => prefs,
                Err(e) => {
                    tracing::error!(
                        error = %e,
                        user_id = %user.id,
                        "timesheet reminders: failed to load reminder prefs"
                    );
                    continue;
                }
            };
            if !Self::due(
                prefs.mode,
                prefs.weekday,
                today.weekday(),
                now_hour,
                reminder_hour,
            ) {
                continue;
            }
            let has_entries = match prefs.mode {
                ReminderMode::Daily => match self.store.list_by_date(today) {
                    Ok(entries) => entries.iter().any(|entry| entry.user_id == Some(user.id)),
                    Err(e) => {
                        tracing::error!(
                            error = %e,
                            user_id = %user.id,
                            "timesheet reminders: failed to list today's entries"
                        );
                        continue;
                    }
                },
                ReminderMode::Weekly => {
                    let monday = crate::reminders::monday_of(today);
                    match self
                        .store
                        .list_range_for_user(monday, monday + (6).days(), user.id)
                    {
                        Ok(entries) => !entries.is_empty(),
                        Err(e) => {
                            tracing::error!(
                                error = %e,
                                user_id = %user.id,
                                "timesheet reminders: failed to list this week's entries"
                            );
                            continue;
                        }
                    }
                }
                ReminderMode::Off => continue,
            };
            if has_entries {
                continue;
            }
            let key = user.id.to_string();
            let day = today.strftime("%Y-%m-%d").to_string();
            if state.get(&key) == Some(&day) {
                continue;
            }
            let track_url = format!(
                "{base}/timesheets/{}",
                if prefs.mode == ReminderMode::Weekly {
                    "week"
                } else {
                    "day"
                }
            );
            let update_url = format!("{base}/timesheets/week#reminders");
            let name = user.name.split_whitespace().next().unwrap_or(&user.name);
            let text = render_timesheet_reminder(
                name,
                prefs.mode,
                prefs.weekday,
                reminder_hour,
                &org.name,
                &track_url,
                &update_url,
            );
            let msg = EmailMessage {
                to: vec![user.email.trim().to_string()],
                subject: "It's time to track time".into(),
                text,
                html: None,
                attachments: vec![],
                from_name: from_name.clone(),
                reply_to: reply_to.clone(),
            };
            match guard.deliver(&cfg, self.sender.as_ref(), &msg, "timesheet", now) {
                Ok(crate::bulk_mail::BulkOutcome::Sent) => {
                    state.insert(key, day);
                    changed = true;
                    audit.record("timesheet_reminder_sent", &user.email, now);
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::error!(error = %e, email = %user.email, "timesheet reminder failed");
                    audit.record("timesheet_reminder_failed", &user.email, now);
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
    use crate::auth::{Role, User};
    use crate::domain::ReminderPrefs;
    use crate::email::RecordingEmailSender;
    use crate::store::Store;
    use std::sync::Arc;

    fn user(email: &str) -> User {
        User {
            id: uuid::Uuid::new_v4(),
            name: "Emanuele Ciurleo".into(),
            email: email.into(),
            role: Role::Member,
            active: true,
            default_rate_minor: 0,
            cost_rate_minor: 0,
            password_hash: "x".into(),
            created_at: Timestamp::now(),
            session_version: 0,
        }
    }

    fn entry(user_id: uuid::Uuid, date: CivilDate) -> crate::domain::Entry {
        crate::domain::Entry {
            imported: None,
            id: uuid::Uuid::new_v4(),
            date,
            customer_id: uuid::Uuid::new_v4(),
            user_id: Some(user_id),
            project_code: crate::domain::ProjectCode("P1".into()),
            task_code: None,
            hours: crate::domain::Hours(100),
            note: String::new(),
            billable: true,
            source: crate::domain::Source::Manual,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    #[test]
    fn suppresses_a_daily_reminder_when_the_day_has_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let u = user("emanuele@example.test");
        store.put_user(&u).unwrap();
        store
            .put_reminder_prefs(
                u.id,
                ReminderPrefs {
                    mode: ReminderMode::Daily,
                    weekday: None,
                },
            )
            .unwrap();
        let today = CivilDate::new(2026, 10, 5).unwrap();
        store.put_entry(&entry(u.id, today)).unwrap();
        std::fs::write(
            store.root().join("config.json"),
            r#"{"public_url":"https://time.example.test","reminder_hour":0}"#,
        )
        .unwrap();
        let recorder = Arc::new(RecordingEmailSender::default());
        let job = TimesheetReminderJob::new(
            store.clone(),
            recorder.clone(),
            store.root(),
            "TatuTime".into(),
        );
        job.run(today.at(12, 0, 0, 0).in_tz("UTC").unwrap().timestamp());
        assert!(recorder.messages().is_empty(), "the day already has time");
    }

    #[test]
    fn weekly_counts_the_whole_week_and_sends_on_the_chosen_day() {
        // A Friday entry suppresses a weekly-Monday run: the range is the
        // whole Monday-Sunday week, not just Monday-to-today.
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let u = user("emanuele@example.test");
        store.put_user(&u).unwrap();
        store
            .put_reminder_prefs(
                u.id,
                ReminderPrefs {
                    mode: ReminderMode::Weekly,
                    weekday: Some(ReminderWeekday::Monday),
                },
            )
            .unwrap();
        let monday = CivilDate::new(2026, 10, 5).unwrap();
        let friday = CivilDate::new(2026, 10, 9).unwrap();
        store.put_entry(&entry(u.id, friday)).unwrap();
        std::fs::write(
            store.root().join("config.json"),
            r#"{"public_url":"https://time.example.test","reminder_hour":0}"#,
        )
        .unwrap();
        let recorder = Arc::new(RecordingEmailSender::default());
        let job = TimesheetReminderJob::new(
            store.clone(),
            recorder.clone(),
            store.root(),
            "TatuTime".into(),
        );
        job.run(monday.at(12, 0, 0, 0).in_tz("UTC").unwrap().timestamp());
        assert!(recorder.messages().is_empty(), "the week already has time");

        // A weekly-Friday user with no entries gets the week link on Friday.
        let u2 = user("friday@example.test");
        store.put_user(&u2).unwrap();
        store
            .put_reminder_prefs(
                u2.id,
                ReminderPrefs {
                    mode: ReminderMode::Weekly,
                    weekday: Some(ReminderWeekday::Friday),
                },
            )
            .unwrap();
        job.run(friday.at(12, 0, 0, 0).in_tz("UTC").unwrap().timestamp());
        let sent = recorder.messages();
        assert_eq!(sent.len(), 1, "the Friday user is due");
        assert!(sent[0].text.contains("this week"));
        assert!(sent[0].text.contains("/timesheets/week"));
    }

    #[test]
    fn due_respects_weekdays_and_the_hour() {
        use crate::time::Weekday;
        assert!(TimesheetReminderJob::due(
            ReminderMode::Daily,
            None,
            Weekday::Monday,
            16,
            16
        ));
        assert!(!TimesheetReminderJob::due(
            ReminderMode::Daily,
            None,
            Weekday::Saturday,
            16,
            16
        ));
        assert!(!TimesheetReminderJob::due(
            ReminderMode::Daily,
            None,
            Weekday::Monday,
            15,
            16
        ));
        assert!(TimesheetReminderJob::due(
            ReminderMode::Weekly,
            Some(ReminderWeekday::Friday),
            Weekday::Friday,
            16,
            16
        ));
        assert!(!TimesheetReminderJob::due(
            ReminderMode::Weekly,
            Some(ReminderWeekday::Friday),
            Weekday::Thursday,
            16,
            16
        ));
        assert!(!TimesheetReminderJob::due(
            ReminderMode::Off,
            None,
            Weekday::Monday,
            16,
            16
        ));
    }

    #[test]
    fn sends_one_daily_reminder_and_remembers_the_day() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let u = user("emanuele@example.test");
        store.put_user(&u).unwrap();
        store
            .put_reminder_prefs(
                u.id,
                ReminderPrefs {
                    mode: ReminderMode::Daily,
                    weekday: None,
                },
            )
            .unwrap();
        std::fs::write(
            store.root().join("config.json"),
            r#"{"public_url":"https://time.example.test","reminder_hour":0}"#,
        )
        .unwrap();
        let recorder = Arc::new(RecordingEmailSender::default());
        let job = TimesheetReminderJob::new(
            store.clone(),
            recorder.clone(),
            store.root(),
            "TatuTime".into(),
        );
        // A Monday at 12:00 UTC; reminder_hour 0 makes the hour gate pass.
        let now = CivilDate::new(2026, 10, 5)
            .unwrap()
            .at(12, 0, 0, 0)
            .in_tz("UTC")
            .unwrap()
            .timestamp();
        job.run(now);
        let sent = recorder.messages();
        assert_eq!(sent.len(), 1, "one reminder");
        assert_eq!(sent[0].to, vec!["emanuele@example.test".to_string()]);
        assert_eq!(sent[0].subject, "It's time to track time");
        assert!(sent[0].text.starts_with("Emanuele,\n"));
        assert!(
            sent[0]
                .text
                .contains("Track time: https://time.example.test/timesheets/day")
        );
        job.run(now);
        assert_eq!(recorder.messages().len(), 1, "one per day");
    }
}
