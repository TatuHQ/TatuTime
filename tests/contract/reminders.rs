use crate::support::*;

use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn reminders_default_off_and_round_trip() {
    let (app, _d) = app().await;

    let (s, body) = json_req(&app, "GET", "/api/me/reminders", None).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "off");
    assert!(body["weekday"].is_null(), "default has no weekday: {body}");

    // Weekly without a weekday is refused before anything is written.
    let (s, body) = json_req(
        &app,
        "PUT",
        "/api/me/reminders",
        Some(json!({"mode": "weekly"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"]["code"], "validation_failed");

    let (s, body) = json_req(
        &app,
        "PUT",
        "/api/me/reminders",
        Some(json!({"mode": "weekly", "weekday": "monday"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "weekly");
    assert_eq!(body["weekday"], "monday");

    let (s, body) = json_req(&app, "GET", "/api/me/reminders", None).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["weekday"], "monday", "round-trips: {body}");

    // A daily schedule clears the weekday.
    let (s, body) = json_req(
        &app,
        "PUT",
        "/api/me/reminders",
        Some(json!({"mode": "daily", "weekday": "monday"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "daily");
    assert!(body["weekday"].is_null(), "{body}");
}

#[tokio::test]
async fn reminders_require_a_session() {
    let (app, _d) = app().await;
    let (s, _b, _c) = raw(&app.router, "GET", "/api/me/reminders", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "member-tier route");

    let (s, _b, _c) = raw(
        &app.router,
        "PUT",
        "/api/me/reminders",
        Some(json!({"mode": "off"})),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "the write is member-tier too");
}
