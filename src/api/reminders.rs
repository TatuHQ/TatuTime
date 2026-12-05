use super::*;
use crate::domain::{ReminderMode, ReminderPrefs, ReminderWeekday};

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderPrefsInput {
    pub mode: ReminderMode,
    #[serde(default)]
    pub weekday: Option<ReminderWeekday>,
}

pub async fn get_reminders(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    let user_id = actor.0.id;
    let prefs = store_blocking("reminder prefs", &app.store, move |s| {
        s.get_reminder_prefs(user_id)
    })
    .await?;
    Ok(Json(serde_json::json!({
        "mode": prefs.mode,
        "weekday": prefs.weekday,
    }))
    .into_response())
}

pub async fn put_reminders(
    State(app): State<AppState>,
    actor: AuthUser,
    ValidJson(input): ValidJson<ReminderPrefsInput>,
) -> ApiResult {
    let user_id = actor.0.id;
    if input.mode == ReminderMode::Weekly && input.weekday.is_none() {
        return Err(ApiError::validation(vec![FieldError::new(
            "weekday",
            "a weekly reminder needs a weekday",
        )]));
    }
    let weekday = match input.mode {
        ReminderMode::Off | ReminderMode::Daily => None,
        ReminderMode::Weekly => input.weekday,
    };
    let prefs = ReminderPrefs {
        mode: input.mode,
        weekday,
    };
    store_blocking("put reminder prefs", &app.store, move |s| {
        s.put_reminder_prefs(user_id, prefs)
    })
    .await?;
    Ok(Json(serde_json::json!({
        "mode": prefs.mode,
        "weekday": prefs.weekday,
    }))
    .into_response())
}
