//! Time capture and calendar: the running timer, ICS/OAuth calendar feeds
//! (#15, #36), notifications (#22) and recurring schedules (#61).

use super::*;

/// Current running timer for the caller, with live elapsed, or null.
pub async fn get_timer(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    match app.store.get_timer(actor.0.id)? {
        Some(t) => {
            let now = app.clock.now();
            let hundredths = elapsed_hundredths(t.started_at, now);
            Ok(Json(serde_json::json!({
                "timer": t,
                "elapsed_seconds": (now - t.started_at).as_secs().max(0),
                "elapsed_hours": Hours(hundredths),
            }))
            .into_response())
        }
        None => Ok(Json(serde_json::Value::Null).into_response()),
    }
}

/// Start a timer (one active per user).
pub async fn start_timer(
    State(app): State<AppState>,
    actor: AuthUser,
    ValidJson(input): ValidJson<StartTimerInput>,
) -> ApiResult {
    if app.store.get_timer(actor.0.id)?.is_some() {
        return Err(ApiError::conflict("a timer is already running"));
    }
    let mut errors = Vec::new();
    if app.store.get_customer(input.customer_id)?.is_none() {
        errors.push(FieldError::new("customer_id", "customer does not exist"));
    }
    let project = app
        .store
        .get_project(input.customer_id, &input.project_code.0)?;
    if project.is_none() {
        errors.push(FieldError::new(
            "project_code",
            "project does not exist for this customer",
        ));
    }
    if let Some(tc) = &input.task_code {
        let task = app
            .store
            .get_task(input.customer_id, &input.project_code.0, &tc.0)?;
        if task.is_none() {
            errors.push(FieldError::new(
                "task_code",
                "task does not exist for this project",
            ));
        }
    }
    if !errors.is_empty() {
        return Err(ApiError::validation(errors));
    }
    let timer = Timer {
        user_id: actor.0.id,
        customer_id: input.customer_id,
        project_code: input.project_code,
        task_code: input.task_code,
        note: input.note,
        started_at: app.clock.now(),
    };
    // QA-03: the pre-check above keeps the serial answer friendly, but it is
    // not the guard — `put_timer_if_none` re-checks existence and writes under
    // one writer lock, so a parallel start that raced past the pre-check loses
    // with 409 instead of being handed a `started_at` that never stuck.
    let timer_for_store = timer.clone();
    store_blocking("put_timer_if_none", &app.store, move |s| {
        s.put_timer_if_none(&timer_for_store)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(timer)).into_response())
}

/// Stop the timer: create a `timer`-sourced entry for the elapsed time.
pub async fn stop_timer(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    let timer = app
        .store
        .get_timer(actor.0.id)?
        .ok_or_else(|| ApiError::not_found("timer"))?;
    let now = app.clock.now();
    let entry = Entry {
        imported: None,
        id: Uuid::new_v4(),
        date: now.to_zoned_datetime(jiff::tz::TimeZone::UTC).date(),
        customer_id: timer.customer_id,
        user_id: Some(timer.user_id),
        project_code: timer.project_code,
        task_code: timer.task_code,
        hours: Hours(elapsed_hundredths(timer.started_at, now)),
        note: timer.note,
        billable: true,
        source: Source::Timer,
        created_at: now,
        updated_at: now,
    };
    // Entry + timer-clear in one lock (review B4): a failure between the
    // two left the timer running, so a retry double-logged.
    // #214: if a concurrent stop claimed the timer between our unlocked read
    // and this transaction, finish_timer refuses — report the same honest 404
    // as the pre-read above, never a phantom double-logged entry.
    let store = app.store.clone();
    let entry_for_store = entry.clone();
    blocking("finish_timer", move || {
        store
            .finish_timer(timer.user_id, &entry_for_store)
            .map_err(|e| match e {
                crate::store::StoreError::NotFound => ApiError::not_found("timer"),
                other => other.into(),
            })
    })
    .await?;
    Ok(Json(&entry).into_response())
}

/// Discard the running timer without creating an entry.
pub async fn discard_timer(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    store_blocking("delete_timer", &app.store, move |s| {
        s.delete_timer(actor.0.id)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------------------------------------------------------------- calendar --

/// List calendar events overlapping the range, from the configured ICS feed
/// (vault key `calendar.ics_url` or `TATU_CALENDAR_ICS`). #15.
pub async fn calendar_events(
    State(app): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> ApiResult {
    let (from, to) = q.dates()?;
    let vault = app.vault.get();
    // #36: Google/Microsoft OAuth providers take precedence when configured;
    // otherwise the #15 ICS feed remains the default (locked decision).
    if let Some(source) = crate::calendar_oauth::configured_provider(vault.as_deref())
        .and_then(|p| crate::calendar_oauth::source_for(&p, vault.as_deref()))
    {
        let events = blocking("calendar provider fetch", move || {
            source.fetch(from, to).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "calendar_fetch",
                    "could not fetch the calendar provider",
                )
            })
        })
        .await?;
        return Ok(Json(serde_json::json!({ "events": events })).into_response());
    }
    let source =
        crate::providers::resolve_secret(vault.as_deref(), "calendar.ics_url", "TATU_CALENDAR_ICS")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "calendar_not_configured",
                    "no calendar feed is configured",
                )
            })?;
    let text = blocking("calendar fetch", move || {
        crate::calendar::fetch_ics(&source).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "calendar_fetch",
                "could not fetch the calendar feed",
            )
        })
    })
    .await?;
    let events = crate::calendar::parse_ics(&text, from, to);
    Ok(Json(serde_json::json!({ "events": events })).into_response())
}

// ---------------------------------------------------------- notifications --

/// `GET /api/calendar/oauth/start` — optional `provider` param (default google).
#[derive(Debug, serde::Deserialize)]
pub struct OAuthStartQuery {
    #[serde(default)]
    provider: Option<String>,
}

/// Starts the OAuth consent flow for a calendar provider (#36, admin). Returns
/// the provider's authorize URL; the browser is redirected there.
pub async fn calendar_oauth_start(
    State(app): State<AppState>,
    Query(q): Query<OAuthStartQuery>,
) -> ApiResult {
    let provider = q
        .provider
        .unwrap_or_else(|| "google".to_owned())
        .to_ascii_lowercase();
    if !matches!(provider.as_str(), "google" | "microsoft") {
        return Err(ApiError::bad_request(
            "provider must be google or microsoft",
        ));
    }
    let cfg_key = match provider.as_str() {
        "google" => "google_calendar_client_id",
        _ => "ms_calendar_client_id",
    };
    let cfg = app.cfg();
    let vault = app.vault.get();
    let client_id = crate::providers::resolve_setting(
        &cfg,
        vault.as_deref(),
        cfg_key,
        &format!("calendar.{provider}.client_id"),
        &provider_env(&provider, "CLIENT_ID"),
    )
    .filter(|s| !s.is_empty())
    .ok_or_else(|| {
        ApiError::validation(vec![crate::domain::FieldError::new(
            "client_id",
            "the provider's OAuth client id is not configured in the vault",
        )])
    })?;
    let redirect = app
        .cfg()
        .get_str("calendar_oauth_redirect", &crate::appconfig::process_env);
    let state = app
        .oauth_flows
        .start(&provider, app.clock.now().as_second());
    let url = crate::calendar_oauth::authorize_url(&provider, &client_id, &redirect, &state);
    Ok(Json(serde_json::json!({ "url": url })).into_response())
}

/// `GET /api/calendar/oauth/callback` — the provider redirects back with these.
#[derive(Debug, serde::Deserialize)]
pub struct OAuthCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
}

/// OAuth callback for the calendar consent flow (#36). Validates the CSRF
/// state, exchanges the code, and stores tokens in the vault — they are never
/// echoed back or logged.
pub async fn calendar_oauth_callback(
    State(app): State<AppState>,
    Query(q): Query<OAuthCallbackQuery>,
) -> ApiResult {
    let code = q.code.unwrap_or_default();
    let state = q.state.unwrap_or_default();
    let Some(provider) = app.oauth_flows.take(&state, app.clock.now().as_second()) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "bad_state",
            "unknown or expired OAuth state",
        ));
    };
    if code.is_empty() {
        return Err(ApiError::bad_request("missing authorization code"));
    }
    let redirect = app
        .cfg()
        .get_str("calendar_oauth_redirect", &crate::appconfig::process_env);
    // Phase A: read the client credentials from the installed vault under the
    // lifecycle gate. The guard is `!Send`, so it must not span the live
    // provider call below.
    let (client_id, client_secret) = {
        let _gate = app.vault.gate();
        let vault = app.vault.get().ok_or_else(|| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "no_vault",
                "secret vault is not enabled (set TATU_SECRET_KEY)",
            )
        })?;
        (
            vault
                .get(&format!("calendar.{provider}.client_id"))
                .unwrap_or_default(),
            vault
                .get(&format!("calendar.{provider}.client_secret"))
                .unwrap_or_default(),
        )
    };
    // The code exchange is a live provider call; run it off the async core.
    let (provider2, code2, cid, cs, red) =
        (provider.clone(), code, client_id, client_secret, redirect);
    let tokens = blocking("oauth exchange", move || {
        crate::calendar_oauth::exchange_code(&provider2, &code2, &cid, &cs, &red).map_err(|_| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "oauth_exchange",
                "authorization code exchange failed",
            )
        })
    })
    .await?;
    let (access, refresh) = tokens;
    // Phase B: re-resolve the installed vault under the gate. A regenerate or
    // disable may have landed while the provider call was in flight; writing
    // through a stale handle would encrypt `secrets.bin` under a key that is no
    // longer installed (#615). `put_many` stores every entry in one encrypted
    // write, so nothing partial reaches disk.
    let mut entries = vec![
        (format!("calendar.{provider}.access_token"), access),
        ("calendar.provider".to_string(), provider.clone()),
    ];
    if !refresh.is_empty() {
        entries.push((format!("calendar.{provider}.refresh_token"), refresh));
    }
    let vault_slot = app.vault.clone();
    blocking("calendar token store", move || {
        store_calendar_tokens(&vault_slot, &entries)
    })
    .await?;
    record_audit(&app, "calendar_oauth", &provider).await;
    Ok(Json(serde_json::json!({ "connected": provider })).into_response())
}

/// Store a calendar token set through the **currently installed** vault, under
/// the lifecycle gate. The slot is re-resolved only after the gate is held, so
/// a regenerate/disable that landed during the provider exchange cannot leave
/// `secrets.bin` encrypted under a key that is no longer installed (#615).
fn store_calendar_tokens(
    slot: &crate::vault::VaultSlot,
    entries: &[(String, String)],
) -> Result<(), ApiError> {
    let _gate = slot.gate();
    let vault = slot.get().ok_or_else(|| {
        // Belt-and-braces: phase A read the client credentials from a vault
        // that therefore has keys, and disable/regenerate refuse while any key
        // exists. This branch only fires for an enabled-but-empty slot.
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_vault",
            "secret vault is not enabled (set TATU_SECRET_KEY)",
        )
    })?;
    vault
        .put_many(entries)
        .map_err(|e| ApiError::internal(format!("vault write failed: {e}")))
}

fn provider_env(provider: &str, suffix: &str) -> String {
    format!("TATU_{}_{}", provider.to_ascii_uppercase(), suffix)
}

/// The caller's notifications, newest first (#22).
pub async fn list_notifications(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    let mut list = store_blocking("list_notifications", &app.store, move |s| {
        s.list_notifications(actor.0.id)
    })
    .await?;
    if list
        .iter()
        .any(|notification| notification.kind == "no_time_today")
    {
        let today = app
            .clock
            .now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let has_time_today = store_blocking("list_range", &app.store, move |s| {
            s.list_range(today, today)
        })
        .await?
        .iter()
        .any(|entry| entry.user_id == Some(actor.0.id));
        list.retain(|notification| {
            notification.kind != "no_time_today"
                || (notification
                    .created_at
                    .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                    .date()
                    == today
                    && !has_time_today)
        });
    }
    // #16's Approvals view is hidden in the GUI, so a stored submission nudge
    // would still send the user to a process that does not exist. Stop listing
    // it alongside the reminder job that stops creating it; the record stays on
    // disk for the release that exposes the approval workflow.
    if !crate::reminders::APPROVALS_AVAILABLE {
        list.retain(|notification| notification.kind != "submit_timesheet");
    }
    list.sort_by_key(|n| std::cmp::Reverse(n.created_at));
    let unread = list.iter().filter(|n| !n.read).count();
    Ok(Json(serde_json::json!({ "notifications": list, "unread": unread })).into_response())
}

/// Mark the caller's notifications read.
pub async fn mark_notifications_read(State(app): State<AppState>, actor: AuthUser) -> ApiResult {
    store_blocking("mark_notifications_read", &app.store, move |s| {
        s.mark_notifications_read(actor.0.id)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// --------------------------------------------------------------- schedules --

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    pub customer_id: Uuid,
    pub cadence: crate::domain::Cadence,
    pub mode: crate::domain::RecurMode,
    #[serde(default)]
    pub retainer_amount_minor: u64,
    pub currency: Currency,
    #[serde(default = "default_active_true")]
    pub active: bool,
}

pub async fn list_schedules(State(app): State<AppState>) -> ApiResult {
    let schedules =
        store_blocking("list_schedules", &app.store, move |s| s.list_schedules()).await?;
    Ok(Json(serde_json::json!({ "schedules": schedules })).into_response())
}

pub async fn create_schedule(
    State(app): State<AppState>,
    ValidJson(input): ValidJson<ScheduleInput>,
) -> ApiResult {
    get_customer(&app.store, input.customer_id)?;
    if input.mode == crate::domain::RecurMode::Retainer && input.retainer_amount_minor == 0 {
        return Err(ApiError::validation(vec![FieldError::new(
            "retainer_amount_minor",
            "must be > 0 for a retainer schedule",
        )]));
    }
    let schedule = crate::domain::RecurringSchedule {
        id: Uuid::new_v4(),
        customer_id: input.customer_id,
        cadence: input.cadence,
        mode: input.mode,
        retainer_amount_minor: input.retainer_amount_minor,
        currency: input.currency,
        active: input.active,
        last_period_end: None,
        created_at: app.clock.now(),
    };
    let schedule_for_store = schedule.clone();
    store_blocking("put_schedule", &app.store, move |s| {
        s.put_schedule(&schedule_for_store)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(schedule)).into_response())
}

/// Body for `PATCH /schedules/{id}` (#136): the management UI's pause/resume.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulePatch {
    pub active: bool,
}

/// Pause or resume a recurring schedule. Identity, cadence and the
/// `last_period_end` cursor are preserved: resuming continues where billing
/// stopped, it does not re-bill a period.
pub async fn update_schedule(
    State(app): State<AppState>,
    Path(id): Path<Uuid>,
    ValidJson(patch): ValidJson<SchedulePatch>,
) -> ApiResult {
    let Some(schedule) = app.store.get_schedule(id)? else {
        return Err(ApiError::not_found("schedule"));
    };
    let updated = crate::domain::RecurringSchedule {
        active: patch.active,
        ..schedule
    };
    let updated_for_store = updated.clone();
    store_blocking("put_schedule", &app.store, move |s| {
        s.put_schedule(&updated_for_store)
    })
    .await?;
    app.audit.record(
        if patch.active {
            "schedule_resumed"
        } else {
            "schedule_paused"
        },
        &format!("{}:{}", id, updated.customer_id),
        app.clock.now(),
    );
    Ok(Json(updated).into_response())
}

pub async fn delete_schedule(State(app): State<AppState>, Path(id): Path<Uuid>) -> ApiResult {
    store_blocking("delete_schedule", &app.store, move |s| {
        s.delete_schedule(id)
    })
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{DisabledReason, VaultSlot, open_for_boot};

    /// #615: the token write must use the vault installed *after* the provider
    /// exchange, never the handle resolved before it. Install a second boot
    /// while the writer waits on the gate and prove the new vault got the data.
    /// This does not prove the helper's gate-before-resolve ordering (a direct
    /// assertion would need a test hook); it proves the post-swap write target.
    #[test]
    fn tokens_are_stored_in_the_vault_installed_after_the_exchange() {
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let first = open_for_boot(first_dir.path(), None, None, true).unwrap();
        let first_vault = first.vault.clone().expect("first vault");
        let second = open_for_boot(second_dir.path(), None, None, true).unwrap();
        let slot = VaultSlot::disabled(DisabledReason::Config);
        slot.install(first);

        let entries = vec![("calendar.provider".to_string(), "google".to_string())];
        let held = slot.gate();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let writer = {
            let slot = slot.clone();
            let entries = entries.clone();
            std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                store_calendar_tokens(&slot, &entries).unwrap();
            })
        };
        started_rx.recv().unwrap();
        // Rotate while the writer waits: it must write into the new vault.
        slot.install(second);
        drop(held);
        writer.join().unwrap();

        assert_eq!(
            slot.get().unwrap().get("calendar.provider").as_deref(),
            Some("google")
        );
        assert!(
            first_vault.get("calendar.provider").is_none(),
            "the vault installed before the exchange must not be written"
        );
    }
}
