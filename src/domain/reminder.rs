//! Per-user timesheet email reminder schedule.
//!
//! Each user owns a [`ReminderPrefs`] describing how often they want a
//! timesheet reminder email. [`ReminderMode::Off`] is the default and disables
//! reminders entirely; [`ReminderMode::Daily`] sends one every day;
//! [`ReminderMode::Weekly`] sends one on a single weekday and therefore
//! requires `weekday` to be set.

use serde::{Deserialize, Serialize};

/// How often a user wants their timesheet reminder email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderMode {
    /// Reminders are disabled.
    #[default]
    Off,
    /// A reminder every day.
    Daily,
    /// A reminder once a week, on [`ReminderWeekday`].
    Weekly,
}

/// The weekday a weekly reminder is sent on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReminderWeekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl ReminderWeekday {
    /// The equivalent jiff weekday.
    pub fn to_jiff(self) -> crate::time::Weekday {
        match self {
            Self::Monday => crate::time::Weekday::Monday,
            Self::Tuesday => crate::time::Weekday::Tuesday,
            Self::Wednesday => crate::time::Weekday::Wednesday,
            Self::Thursday => crate::time::Weekday::Thursday,
            Self::Friday => crate::time::Weekday::Friday,
            Self::Saturday => crate::time::Weekday::Saturday,
            Self::Sunday => crate::time::Weekday::Sunday,
        }
    }

    /// The reminder weekday equivalent to a jiff weekday.
    pub fn from_jiff(weekday: crate::time::Weekday) -> Self {
        match weekday {
            crate::time::Weekday::Monday => Self::Monday,
            crate::time::Weekday::Tuesday => Self::Tuesday,
            crate::time::Weekday::Wednesday => Self::Wednesday,
            crate::time::Weekday::Thursday => Self::Thursday,
            crate::time::Weekday::Friday => Self::Friday,
            crate::time::Weekday::Saturday => Self::Saturday,
            crate::time::Weekday::Sunday => Self::Sunday,
        }
    }
}

/// A user's reminder schedule.
///
/// `mode` selects the cadence; `weekday` is only meaningful for
/// [`ReminderMode::Weekly`], which requires a weekday to be present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReminderPrefs {
    /// The reminder cadence.
    pub mode: ReminderMode,
    /// The weekday for [`ReminderMode::Weekly`]; `None` otherwise.
    #[serde(default)]
    pub weekday: Option<ReminderWeekday>,
}
