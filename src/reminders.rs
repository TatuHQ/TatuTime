//! Reminders (#22). A daily scheduler job checks each user and pushes
//! notifications: "no time logged today" and (on Fridays) "submit your
//! timesheet". The decision is a pure function so it is unit-testable.

use crate::time::*;
use std::sync::Arc;

use crate::domain::Notification;
use crate::scheduler::Job;
use crate::store::Store;

/// Whether the Approvals view is exposed in the GUI. The #16 panel and API
/// exist, but `web/index.html` keeps the rail entry hidden until the approval
/// process ships; a reminder must never advertise an action the user cannot
/// take. Flip this in the same change that unhides the tab.
pub const APPROVALS_AVAILABLE: bool = false;

/// The reminder decisions given what happened for a user on `now`'s day/week.
pub fn decide(
    now: CivilDate,
    has_entries_today: bool,
    week_has_entries: bool,
    week_submitted: bool,
    approvals_available: bool,
) -> Vec<(&'static str, &'static str, &'static str)> {
    let mut out = Vec::new();
    if !has_entries_today {
        out.push((
            "no_time_today",
            "No time logged today",
            "You haven't recorded any time yet today.",
        ));
    }
    if approvals_available
        && now.weekday() == Weekday::Friday
        && week_has_entries
        && !week_submitted
    {
        out.push((
            "submit_timesheet",
            "Submit your timesheet",
            "It's Friday — submit this week's timesheet for approval.",
        ));
    }
    out
}

pub fn monday_of(d: CivilDate) -> CivilDate {
    let offset = (d.weekday().to_monday_zero_offset()) as i64;
    d - (offset).days()
}

pub struct ReminderJob {
    store: Arc<Store>,
}

impl ReminderJob {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
}

impl Job for ReminderJob {
    fn name(&self) -> &str {
        "reminders"
    }
    fn interval_secs(&self) -> i64 {
        24 * 3600 // daily
    }
    fn run(&self, now: Timestamp) {
        let users = match self.store.list_users() {
            Ok(users) => users,
            Err(err) => {
                tracing::error!(error = %err, "reminders: failed to list users");
                return;
            }
        };
        let today = now.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
        let week_start = monday_of(today);
        let week_end = week_start + (6).days();
        // #562: a failed read is not "nobody logged time". Skipping the tick
        // keeps the false "No time logged today" notification from every
        // active user; the next interval retries.
        let week_entries = match self.store.list_range(week_start, week_end) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::error!(error = %err, "reminders: failed to read the week's entries");
                return;
            }
        };
        let submissions = match self.store.list_submissions() {
            Ok(submissions) => submissions,
            Err(err) => {
                tracing::error!(error = %err, "reminders: failed to list submissions");
                return;
            }
        };
        for u in users.iter().filter(|u| u.active) {
            let has_today = week_entries
                .iter()
                .any(|e| e.user_id == Some(u.id) && e.date == today);
            let week_has = week_entries.iter().any(|e| e.user_id == Some(u.id));
            let submitted = submissions.iter().any(|s| {
                s.user_id == u.id
                    && s.week_start == week_start
                    && matches!(
                        s.state,
                        crate::domain::SubmissionState::Submitted
                            | crate::domain::SubmissionState::Approved
                    )
            });
            for (kind, title, body) in
                decide(today, has_today, week_has, submitted, APPROVALS_AVAILABLE)
            {
                let n = Notification {
                    id: uuid::Uuid::new_v4(),
                    kind: kind.to_string(),
                    title: title.to_string(),
                    body: body.to_string(),
                    created_at: now,
                    read: false,
                };
                let _ = self.store.push_notification(u.id, &n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> CivilDate {
        CivilDate::new(
            i16::try_from(y).unwrap(),
            i8::try_from(m).unwrap(),
            i8::try_from(d).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn no_time_triggers_daily() {
        let r = decide(date(2026, 10, 1), false, true, true, true); // Thu
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, "no_time_today");
    }

    #[test]
    fn friday_submission_reminder_only_when_needed() {
        let fri = date(2026, 10, 2); // a Friday
        // has time today, week has entries, not submitted -> submit reminder
        let r = decide(fri, true, true, false, true);
        assert!(r.iter().any(|x| x.0 == "submit_timesheet"));
        // already submitted -> no submit reminder
        let r2 = decide(fri, true, true, true, true);
        assert!(!r2.iter().any(|x| x.0 == "submit_timesheet"));
    }

    #[test]
    fn submission_reminder_is_suppressed_while_approvals_are_hidden() {
        // #16's Approvals view is hidden in the GUI, so the Friday nudge would
        // point at a process the user cannot reach. Only the habit reminder
        // remains until the rail entry returns.
        let fri = date(2026, 10, 2);
        let r = decide(fri, true, true, false, false);
        assert!(r.is_empty());
        let r2 = decide(fri, false, true, false, false);
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].0, "no_time_today");
    }

    #[test]
    fn monday_of_is_correct() {
        assert_eq!(monday_of(date(2026, 10, 2)), date(2026, 9, 28)); // Fri -> Mon
        assert_eq!(monday_of(date(2026, 10, 5)), date(2026, 10, 5)); // already Monday
    }
}

#[cfg(test)]
mod job_tests {
    use super::*;
    use crate::auth::{Role, User};
    #[test]
    fn job_pushes_no_time_reminder() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(dir.path().join("data")).unwrap());
        let user = User {
            id: uuid::Uuid::new_v4(),
            name: "A".into(),
            email: "a@b.co".into(),
            role: Role::Member,
            active: true,
            default_rate_minor: 0,
            cost_rate_minor: 0,
            password_hash: String::new(),
            created_at: Timestamp::now(),
            session_version: 1,
        };
        store.put_user(&user).unwrap();
        let now = jiff::Timestamp::new(1_730_000_000, 0).unwrap(); // a weekday
        ReminderJob::new(store.clone()).run(now);
        let notes = store.list_notifications(user.id).unwrap();
        assert!(notes.iter().any(|n| n.kind == "no_time_today"), "{notes:?}");
    }
}
