use crate::support::*;

use axum::http::StatusCode;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn report_groups_by_project_with_effective_rate() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await; // 60.00/h default
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "STD", json!({})).await;
    new_project(&app, cid, "PREM", json!({"rate_minor": 12000})).await; // 120.00/h override

    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "STD", json!(2), "2026-10-02")),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "PREM", json!(2), "2026-10-02")),
    )
    .await;

    let (status, summary) = json_req(
        &app,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=project",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = summary["rows"].as_array().unwrap();
    let prem = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().ends_with("PREM"))
        .unwrap();
    let std = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().ends_with("STD"))
        .unwrap();
    assert_eq!(prem["amount_minor"], 24000, "2h * 120.00 = 240.00");
    assert_eq!(std["amount_minor"], 12000, "2h * 60.00 = 120.00");
}

#[tokio::test]
async fn unbilled_report_carries_amounts_and_stops_at_issue() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 5000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "STD", json!({"rate_minor": 6000})).await;
    new_project(&app, cid, "PREM", json!({"rate_minor": 12000})).await;

    // 2h @ 60.00 and 1h @ 120.00 are billable; 3h non-billable is not.
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "STD", json!(2), "2026-10-02")),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "PREM", json!(1), "2026-10-03")),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-04","customer_id":cid,"project_code":"STD","hours":3,"billable":false})),
    )
    .await;

    let path = "/api/reports/unbilled?from=2026-10-01&to=2026-10-07&group=project";
    let (status, report) = json_req(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["group"], "project");
    assert_eq!(
        report["total_hours"], 3.0,
        "non-billable time is not unbilled"
    );
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let std = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().ends_with("STD"))
        .unwrap();
    let prem = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().ends_with("PREM"))
        .unwrap();
    assert_eq!(std["amount_minor"], 12000, "2h * 60.00 = 120.00");
    assert_eq!(prem["amount_minor"], 12000, "1h * 120.00 = 120.00");
    assert_eq!(std["currency"], "EUR");
    assert_eq!(report["totals"][0]["currency"], "EUR");
    assert_eq!(report["totals"][0]["amount_minor"], 24000);

    // A draft stays billable: unbilled is unchanged until the invoice is issued.
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let (_, still) = json_req(&app, "GET", path, None).await;
    assert_eq!(
        still["total_hours"], 3.0,
        "a draft invoice does not claim time yet"
    );
    assert_eq!(still["totals"][0]["amount_minor"], 24000);

    let iid = inv["id"].as_str().unwrap();
    let (issued, body) = json_req(&app, "POST", &format!("/api/invoices/{iid}/issue"), None).await;
    assert_eq!(issued, StatusCode::OK, "{body}");

    let (status, empty) = json_req(&app, "GET", path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        empty["total_hours"], 0.0,
        "issued time is no longer unbilled"
    );
    assert_eq!(empty["rows"].as_array().unwrap().len(), 0);
    assert_eq!(empty["totals"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn unbilled_report_rejects_an_unknown_grouping() {
    let (app, _d) = app().await;
    let (status, body) = json_req(
        &app,
        "GET",
        "/api/reports/unbilled?from=2026-10-01&to=2026-10-07&group=person",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "bad_request");
}

#[tokio::test]
async fn csv_export_quotes_and_escapes_note() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime, Inc.", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let body = json!({
        "date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":1.5,
        "note":"=SUM(A1) injected"
    });
    json_req(&app, "POST", "/api/entries", Some(body)).await;
    let (status, csv) = json_req(
        &app,
        "GET",
        "/api/reports/export.csv?from=2026-10-01&to=2026-10-07",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let text = csv.as_str().unwrap();
    assert!(text.starts_with("date,customer,"), "header present");
    // Formula injection is defused with a leading apostrophe and the comma in
    // the customer name is quoted.
    assert!(
        text.contains("\"TatuTime, Inc.\""),
        "comma field quoted; got: {text}"
    );
    assert!(text.contains("'=SUM(A1)"), "formula escaped; got: {text}");
}

#[tokio::test]
async fn error_shape_never_leaks_internals() {
    let (app, _d) = app().await;
    let (status, body) = json_req(
        &app,
        "GET",
        "/api/entries/00000000-0000-0000-0000-000000000000",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");
    let text = body.to_string();
    for leak in ["data/", "temp", "stack", "No such file", "store.rs"] {
        assert!(!text.contains(leak), "error body leaked {leak:?}");
    }
}

#[tokio::test]
async fn update_entry_can_move_day() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let (_, entry) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(1), "2026-10-02")),
    )
    .await;
    let eid = entry["id"].as_str().unwrap();

    let (status, updated) = json_req(
        &app,
        "PUT",
        &format!("/api/entries/{eid}"),
        Some(entry_body(cid, "P1", json!(1), "2026-10-03")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["date"], "2026-10-03");
    // Old day now empty, new day has it.
    let (_, old) = json_req(&app, "GET", "/api/entries?date=2026-10-02", None).await;
    assert!(old["entries"].as_array().unwrap().is_empty());
    let (_, new) = json_req(&app, "GET", "/api/entries?date=2026-10-03", None).await;
    assert_eq!(new["entries"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn oversized_note_rejected() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let body = json!({
        "date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":1,
        "note": "x".repeat(501)
    });
    let (status, _) = json_req(&app, "POST", "/api/entries", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn entry_billable_defaults_true_and_persists_false() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;

    // Omitted -> billable true.
    let (_, def) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(1), "2026-10-02")),
    )
    .await;
    assert_eq!(def["billable"], true);

    // Explicit false persists.
    let body = json!({
        "date": "2026-10-03", "customer_id": cid, "project_code": "P1",
        "hours": 2, "note": "internal", "billable": false
    });
    let (_, nb) = json_req(&app, "POST", "/api/entries", Some(body)).await;
    assert_eq!(nb["billable"], false);
    let eid = nb["id"].as_str().unwrap();
    let (_, got) = json_req(&app, "GET", &format!("/api/entries/{eid}"), None).await;
    assert_eq!(got["billable"], false);
}

#[tokio::test]
async fn legacy_entry_document_without_billable_reads_true() {
    let (app, d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    // Craft a pre-#20 entry document (no `billable` field) directly on disk.
    let id = uuid::Uuid::new_v4();
    let dir = d.path().join("data").join("entries").join("2026-10-04");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.json")),
        format!(
            r#"{{"id":"{id}","date":"2026-10-04","customer_id":"{cid}","project_code":"P1","hours":3,"note":"","created_at":"2026-10-04T09:00:00Z","updated_at":"2026-10-04T09:00:00Z"}}"#
        ),
    )
    .unwrap();
    let (status, list) = json_req(&app, "GET", "/api/entries?date=2026-10-04", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["entries"][0]["billable"], true);
}

#[tokio::test]
async fn entry_source_defaults_manual() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let (_, e) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(1), "2026-10-02")),
    )
    .await;
    assert_eq!(e["source"], "manual");
}

#[tokio::test]
async fn legacy_entry_document_without_source_reads_manual() {
    let (app, d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let id = uuid::Uuid::new_v4();
    let dir = d.path().join("data").join("entries").join("2026-10-05");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.json")),
        format!(
            r#"{{"id":"{id}","date":"2026-10-05","customer_id":"{cid}","project_code":"P1","hours":2,"note":"","billable":true,"created_at":"2026-10-05T09:00:00Z","updated_at":"2026-10-05T09:00:00Z"}}"#
        ),
    )
    .unwrap();
    let (status, e) = json_req(&app, "GET", &format!("/api/entries/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(e["source"], "manual");
}

#[tokio::test]
async fn locked_entry_rejects_edit_and_delete_but_not_read() {
    let (app, d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    let (_, e) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(1), "2026-10-02")),
    )
    .await;
    let eid: uuid::Uuid = e["id"].as_str().unwrap().parse().unwrap();
    drop(app);

    // Reopen the same data dir with that entry locked (as an invoice would).
    let app2 = app_locked(d.path(), Arc::new(LockOne(Some(eid)))).await;
    let body = json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2,"billable":true});
    let (s_edit, _) = json_req(&app2, "PUT", &format!("/api/entries/{eid}"), Some(body)).await;
    assert_eq!(s_edit, StatusCode::CONFLICT);
    let (s_del, _) = json_req(&app2, "DELETE", &format!("/api/entries/{eid}"), None).await;
    assert_eq!(s_del, StatusCode::CONFLICT);
    let (s_get, _) = json_req(&app2, "GET", &format!("/api/entries/{eid}"), None).await;
    assert_eq!(s_get, StatusCode::OK, "locked entries are still readable");
}

#[tokio::test]
async fn report_applies_person_rate_tier_and_attributes_entry() {
    let (app, _d) = app().await;
    // Customer default 60/h; project rate 30/h.
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 3000})).await;

    // Admin creates a member with a personal default of 45/h.
    let (_s, bob) = json_req(
        &app,
        "POST",
        "/api/users",
        Some(json!({"name":"Bob","email":"bob@test.local","password":"bobpass123","role":"member","default_rate_minor":4500})),
    )
    .await;
    let bob_id = bob["id"].as_str().unwrap().to_string();

    // Bob logs 2h on P1.
    let bob_cookie = login_cookie(&app.router, "bob@test.local", "bobpass123").await;
    let (_s2, entry, _) = raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
        Some(&bob_cookie),
    )
    .await;
    assert_eq!(
        entry["user_id"], bob_id,
        "entry attributed to the logging user"
    );

    // Report: person rate (45) overrides project rate (30) -> 2h * 45 = 90.00 = 9000.
    let (_s3, summary) = json_req(
        &app,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=customer",
        None,
    )
    .await;
    assert_eq!(summary["rows"][0]["amount_minor"], 9000);
}

#[tokio::test]
async fn report_splits_billable_and_groups_by_person() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 6000})).await;
    // 3h billable + 2h non-billable, both by the admin.
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":3})),
    )
    .await;
    json_req(&app, "POST", "/api/entries", Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2,"billable":false}))).await;

    let (_, s) = json_req(
        &app,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=customer",
        None,
    )
    .await;
    assert_eq!(s["billable_hours"], 3.0);
    assert_eq!(s["nonbillable_hours"], 2.0);
    assert_eq!(s["total_hours"], 5.0);

    // billable=true scopes rows to billable only (3h).
    let (_, sb) = json_req(
        &app,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=customer&billable=true",
        None,
    )
    .await;
    assert_eq!(sb["rows"][0]["hours"], 3.0);

    // group=person yields one row for the admin.
    let (_, sp) = json_req(
        &app,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=person",
        None,
    )
    .await;
    assert_eq!(sp["group"], "person");
    assert_eq!(sp["rows"][0]["label"], "Admin");
}

#[tokio::test]
async fn monthly_report_groups_time_across_months_and_tasks() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    for (code, name) in [("T1", "Design"), ("T2", "Build")] {
        let (status, task) = json_req(
            &app,
            "POST",
            &format!("/api/customers/{cid}/projects/P1/tasks"),
            Some(json!({"code": code, "name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create task: {task}");
    }
    let entries = [
        json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","task_code":"T1","hours":2}),
        json!({"date":"2026-10-03","customer_id":cid,"project_code":"P1","task_code":"T2","hours":1.5,"billable":false}),
        json!({"date":"2026-11-05","customer_id":cid,"project_code":"P1","hours":1}),
    ];
    for body in entries {
        let (status, created) = json_req(&app, "POST", "/api/entries", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "create entry: {created}");
    }

    let (status, report) = json_req(
        &app,
        "GET",
        "/api/reports/monthly?from=2026-10-01&to=2026-11-30&group=task",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["group"], "task");
    assert_eq!(report["months"], json!(["2026-10", "2026-11"]));
    assert_eq!(report["total_hours"], 4.5);
    assert_eq!(report["billable_hours"], 3.0);
    assert_eq!(report["nonbillable_hours"], 1.5);
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "two tasks plus the untasked row: {rows:?}");
    let design = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().contains("Design"))
        .expect("task label resolves its name");
    assert_eq!(design["hours"], 2.0);
    assert_eq!(
        design["months"],
        json!([
            {"month": "2026-10", "hours": 2.0},
            {"month": "2026-11", "hours": 0.0}
        ]),
        "a month with no time is zero-filled, not omitted"
    );
    let untasked = rows
        .iter()
        .find(|r| r["label"].as_str().unwrap().contains("(no task)"))
        .unwrap();
    assert_eq!(untasked["hours"], 1.0);

    // The same range grouped by customer/project still reconciles.
    for group in ["customer", "project"] {
        let (status, report) = json_req(
            &app,
            "GET",
            &format!("/api/reports/monthly?from=2026-10-01&to=2026-11-30&group={group}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rows = report["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{group}: {rows:?}");
        assert_eq!(rows[0]["hours"], 4.5, "{group}");
        assert_eq!(rows[0]["months"][0]["hours"], 3.5, "{group}");
        assert_eq!(rows[0]["months"][1]["hours"], 1.0, "{group}");
    }

    // A billable filter scopes the rows; the report totals keep the full set
    // (the same convention as /reports/summary).
    let (status, filtered) = json_req(
        &app,
        "GET",
        "/api/reports/monthly?from=2026-10-01&to=2026-11-30&group=task&billable=true",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["total_hours"], 4.5);
    let rows = filtered["rows"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        2,
        "only the billable task and untasked rows remain"
    );
    assert!(rows.iter().all(|r| r["hours"] != 1.5));

    // Unknown groupings are the documented 400, never a silent fallback.
    let (status, body) = json_req(
        &app,
        "GET",
        "/api/reports/monthly?from=2026-10-01&to=2026-11-30&group=week",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn profitability_revenue_vs_cost() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 6000})).await;
    // Bob: cost rate 20/h.
    json_req(&app, "POST", "/api/users", Some(json!({"name":"Bob","email":"bob@t.local","password":"bobpass123","role":"member","cost_rate_minor":2000}))).await;
    let bob = login_cookie(&app.router, "bob@t.local", "bobpass123").await;
    // Bob logs 2h billable (revenue 2x60=12000, labour cost 2x20=4000).
    raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
        Some(&bob),
    )
    .await;
    // billable expense 5000.
    json_req(
        &app,
        "POST",
        "/api/expenses",
        Some(json!({"date":"2026-10-03","customer_id":cid,"amount_minor":5000,"currency":"EUR"})),
    )
    .await;
    // invoice (12000 + 5000 = 17000) and issue.
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
        None,
    )
    .await;

    let (s, prof) = json_req(
        &app,
        "GET",
        "/api/reports/profitability?from=2026-10-01&to=2026-10-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let row = prof["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == "TatuTime")
        .expect("TatuTime row");
    assert_eq!(row["revenue_minor"], 17000);
    assert_eq!(row["cost_minor"], 9000); // 5000 expense + 4000 labour
    assert_eq!(row["margin_minor"], 8000);
}

#[tokio::test]
async fn invoice_report_and_export() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 6000})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":3})),
    )
    .await;
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
        None,
    )
    .await;

    let (s, rep) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rep["issued"], 1);
    assert_eq!(rep["revenue_by_currency"]["EUR"], 18000); // 3h * 60
    let row = &rep["rows"][0];
    assert_eq!(row["label"], "TatuTime");
    assert_eq!(row["revenue_minor"], 18000);

    let (s2, csv) = json_req(&app, "GET", "/api/invoices/export.csv", None).await;
    assert_eq!(s2, StatusCode::OK);
    let text = csv.as_str().unwrap();
    assert!(text.starts_with("number,customer,"), "csv header: {text}");
    assert!(text.contains("INV-0001") && text.contains("TatuTime"));
}

#[tokio::test]
async fn reports_partition_by_currency_and_never_sum_cents_across_it() {
    // #186: a customer may hold projects in different currencies (#11), so
    // every grouping level must produce per-currency rows — previously the
    // EUR and USD cents were added into a single number.
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap().to_string();
    new_project(&app, &cid, "P-EUR", json!({"rate_minor": 6000})).await;
    new_project(
        &app,
        &cid,
        "P-USD",
        json!({"rate_minor": 5000, "currency": "USD"}),
    )
    .await;
    for (proj, hours) in [("P-EUR", 2), ("P-USD", 3)] {
        let (s, e) = json_req(
            &app,
            "POST",
            "/api/entries",
            Some(entry_body(&cid, proj, json!(hours), "2026-10-02")),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{e}");
    }

    for group in ["customer", "project", "person", "week"] {
        let (s, rep) = json_req(
            &app,
            "GET",
            &format!("/api/reports/summary?from=2026-10-01&to=2026-10-07&group={group}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let rows = rep["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{group}: one row per currency, got {rows:?}");
        let eur = rows
            .iter()
            .find(|r| r["currency"] == "EUR")
            .expect("EUR row");
        let usd = rows
            .iter()
            .find(|r| r["currency"] == "USD")
            .expect("USD row");
        assert_eq!(eur["amount_minor"], 12000, "{group}"); // 2h * 60.00
        assert_eq!(usd["amount_minor"], 15000, "{group}"); // 3h * 50.00
        // Week rows no longer smuggle the currency into the key.
        assert!(
            !rows
                .iter()
                .any(|r| r["key"].as_str().unwrap().contains('|')),
            "{group}: keys are labels, currency rides its own field"
        );
    }

    // Invoice report + profitability partition the same way.
    for (proj, amount) in [("P-EUR", 12000u64), ("P-USD", 15000)] {
        let (_, inv) = json_req(
            &app,
            "POST",
            "/api/invoices",
            Some(json!({
                "customer_id": cid,
                "from": "2026-10-01",
                "to": "2026-10-07",
                "project_codes": [proj],
                "include_expenses": false,
            })),
        )
        .await;
        assert_eq!(inv["total_minor"], amount);
        json_req(
            &app,
            "POST",
            &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
            None,
        )
        .await;
    }
    let (_s, rep) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "one row per (customer, currency): {rows:?}");
    assert_eq!(rep["revenue_by_currency"]["EUR"], 12000);
    assert_eq!(rep["revenue_by_currency"]["USD"], 15000);

    let (_s, prof) = json_req(
        &app,
        "GET",
        "/api/reports/profitability?from=2026-10-01&to=2026-10-31",
        None,
    )
    .await;
    let rows = prof["rows"].as_array().unwrap();
    let tatu: Vec<&Value> = rows.iter().filter(|r| r["label"] == "TatuTime").collect();
    assert_eq!(tatu.len(), 2, "profitability splits by currency: {rows:?}");
    let eur = tatu.iter().find(|r| r["currency"] == "EUR").unwrap();
    let usd = tatu.iter().find(|r| r["currency"] == "USD").unwrap();
    assert_eq!(eur["revenue_minor"], 12000);
    assert_eq!(usd["revenue_minor"], 15000);
}

#[tokio::test]
async fn budget_report_shows_burn() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(
        &app,
        cid,
        "P1",
        json!({"budget_hours": 1000, "budget_amount_minor": 60000}),
    )
    .await;
    let (s, _) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(6), "2026-10-02")),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (sb, body) = json_req(&app, "GET", "/api/reports/budgets", None).await;
    assert_eq!(sb, StatusCode::OK);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["project"], "P1");
    assert_eq!(rows[0]["burn_hours"], 6.0);
    assert_eq!(rows[0]["hours_pct"], 60.0);
    assert_eq!(rows[0]["over"], false);
    assert_eq!(rows[0]["burn_amount_minor"], 36000);
    assert_eq!(rows[0]["amount_pct"], 60.0);
}

#[tokio::test]
async fn management_reports_are_admin_only() {
    // Review A4: cost rates / budgets must not be visible to members.
    let (app, _d) = app().await;
    json_req(
        &app,
        "POST",
        "/api/users",
        Some(json!({"name":"M","email":"repmember@t.local","password":"memberpass1","role":"member"})),
    )
    .await;
    let member = login_cookie(&app.router, "repmember@t.local", "memberpass1").await;
    for path in [
        "/api/reports/projects",
        "/api/reports/profitability",
        "/api/reports/budgets",
        "/api/reports/receivables",
    ] {
        let (s, _, _) = raw(&app.router, "GET", path, None, Some(&member)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path} must be admin-only");
    }
    // Anonymous callers get 401, not 403 — no existence leak.
    for path in [
        "/api/reports/projects",
        "/api/reports/profitability",
        "/api/reports/budgets",
    ] {
        let (s, _) = anon_req(&app, "GET", path, None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{path} must require a session");
    }
    // Members keep their own summary/export.
    let (s, _, _) = raw(
        &app.router,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07",
        None,
        Some(&member),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn project_profitability_attributes_revenue_cost_and_rate() {
    // #638: the admin project report rolls labour + expenses + invoice lines
    // into per-project rows with the realized rate.
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 6000})).await;
    // Bob: cost rate 20/h.
    json_req(&app, "POST", "/api/users", Some(json!({"name":"Bob","email":"bob@t.local","password":"bobpass123","role":"member","cost_rate_minor":2000}))).await;
    let bob = login_cookie(&app.router, "bob@t.local", "bobpass123").await;
    // Bob logs 2h billable on P1 (labour cost 2x20 = 4000).
    raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
        Some(&bob),
    )
    .await;
    // Billable expense 5000 on P1.
    json_req(
        &app,
        "POST",
        "/api/expenses",
        Some(json!({"date":"2026-10-03","customer_id":cid,"amount_minor":5000,"currency":"EUR","project_code":"P1"})),
    )
    .await;
    // Invoice over the period (12000 labour + 5000 expense = 17000) and issue.
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let (si, _) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(si, StatusCode::OK);

    let (s, rep) = json_req(
        &app,
        "GET",
        "/api/reports/projects?from=2026-10-01&to=2026-10-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one project row: {rows:?}");
    let row = &rows[0];
    assert_eq!(row["customer_id"], cid);
    assert_eq!(row["customer"], "TatuTime");
    assert_eq!(row["project_code"], "P1");
    assert_eq!(row["project"], "P1");
    assert_eq!(row["currency"], "EUR");
    assert_eq!(row["revenue_minor"], 17000);
    assert_eq!(row["cost_minor"], 9000); // 4000 labour + 5000 expense
    assert_eq!(row["margin_minor"], 8000);
    assert_eq!(row["hours_hundredths"], 200);
    // 17000 * 100 / 200 = 8500 minor per hour.
    assert_eq!(row["effective_rate_minor"], 8500);
}

#[tokio::test]
async fn project_profitability_unassigned_rows_never_invent_a_project() {
    // #638: invoice lines and expenses without a resolvable project code roll
    // into an Unassigned row per customer/currency — the report never invents
    // a project for them. Manual invoices carry `today` as their period, so
    // the query window is built around the current date.
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 5000})).await;

    // Manual invoice: one P1 line (1.00 x 50.00 = 5000) and one unattributed
    // line (2.00 x 25.00 = 5000), then issue.
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices/manual",
        Some(json!({"customer_id":cid,"lines":[
            {"description":"Tattoo","item_kind":"service","quantity_hundredths":100,"unit_price_minor":5000,"project_code":"P1"},
            {"description":"Consult","item_kind":"service","quantity_hundredths":200,"unit_price_minor":2500}]})),
    )
    .await;
    assert_eq!(inv["status"], "draft");
    let (si, _) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(si, StatusCode::OK);
    // An unattributed billable expense joins the same Unassigned row.
    let today = {
        use tatu_time::clock::{Clock, SystemClock};
        SystemClock.today()
    };
    json_req(
        &app,
        "POST",
        "/api/expenses",
        Some(json!({"date":today.to_string(),"customer_id":cid,"amount_minor":3000,"currency":"EUR"})),
    )
    .await;

    let from = today.checked_add(jiff::Span::new().days(-2)).unwrap();
    let to = today.checked_add(jiff::Span::new().days(2)).unwrap();
    let (s, rep) = json_req(
        &app,
        "GET",
        &format!("/api/reports/projects?from={from}&to={to}"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "P1 + Unassigned: {rows:?}");
    let p1 = rows
        .iter()
        .find(|r| r["project_code"] == "P1")
        .expect("P1 row");
    assert_eq!(p1["revenue_minor"], 5000);
    assert_eq!(p1["cost_minor"], 0);
    assert_eq!(p1["hours_hundredths"], 0);
    assert_eq!(p1["effective_rate_minor"], Value::Null);
    let unassigned = rows
        .iter()
        .find(|r| r["project_code"].is_null())
        .expect("Unassigned row");
    assert_eq!(unassigned["project"], "Unassigned");
    assert_eq!(unassigned["customer"], "TatuTime");
    assert_eq!(unassigned["currency"], "EUR");
    assert_eq!(unassigned["revenue_minor"], 5000);
    assert_eq!(unassigned["cost_minor"], 3000);
    assert_eq!(unassigned["margin_minor"], 2000);
}

#[tokio::test]
async fn project_profitability_separates_currencies_and_skips_drafts() {
    // #638: money is per currency (no FX, #186) and draft invoices never count
    // as revenue — but their entries still show as cost/hours.
    let (app, _d) = app().await;
    let eur = new_customer(&app, "Euro Ink", "EUR", 6000).await;
    let eur_id = eur["id"].as_str().unwrap();
    new_project(&app, eur_id, "P-EUR", json!({"rate_minor": 6000})).await;
    let usd = new_customer(&app, "Dollar Ink", "USD", 5000).await;
    let usd_id = usd["id"].as_str().unwrap();
    new_project(
        &app,
        usd_id,
        "P-USD",
        json!({"rate_minor": 5000, "currency": "USD"}),
    )
    .await;

    // EUR: 2h billable (12000) invoiced and issued.
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":eur_id,"project_code":"P-EUR","hours":2})),
    )
    .await;
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":eur_id,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let (si, _) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(si, StatusCode::OK);

    // USD: 3h billable (15000) invoiced but left as draft.
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-03","customer_id":usd_id,"project_code":"P-USD","hours":3})),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":usd_id,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;

    let (s, rep) = json_req(
        &app,
        "GET",
        "/api/reports/projects?from=2026-10-01&to=2026-10-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "one row per customer/currency: {rows:?}");
    let eur_row = rows
        .iter()
        .find(|r| r["currency"] == "EUR")
        .expect("EUR row");
    assert_eq!(eur_row["project_code"], "P-EUR");
    assert_eq!(eur_row["revenue_minor"], 12000);
    assert_eq!(eur_row["hours_hundredths"], 200);
    assert_eq!(eur_row["effective_rate_minor"], 6000);
    let usd_row = rows
        .iter()
        .find(|r| r["currency"] == "USD")
        .expect("USD row");
    assert_eq!(usd_row["project_code"], "P-USD");
    assert_eq!(
        usd_row["revenue_minor"], 0,
        "draft invoices are not revenue"
    );
    assert_eq!(usd_row["hours_hundredths"], 300);
    // Zero revenue over real hours truncates to a zero rate; null is only
    // for rows without any billable hours.
    assert_eq!(usd_row["effective_rate_minor"], 0);
}

#[tokio::test]
async fn project_profitability_range_cap_is_400_inclusive_days() {
    // QA-08 reaches the project report too: the store's 400-inclusive-day cap
    // surfaces as the documented 400 naming the cap, never a silent truncation.
    let (app, _d) = app().await;

    // 400 inclusive days: a difference of 399 is within the cap.
    let (ok, body) = json_req(
        &app,
        "GET",
        "/api/reports/projects?from=2025-01-01&to=2026-02-04",
        None,
    )
    .await;
    assert_eq!(ok, StatusCode::OK, "{body}");

    // 401 inclusive days: one day more is refused with the cap in the message.
    let (over, body) = json_req(
        &app,
        "GET",
        "/api/reports/projects?from=2025-01-01&to=2026-02-05",
        None,
    )
    .await;
    assert_eq!(over, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("400"),
        "the refusal must name the cap: {body}"
    );
}

#[tokio::test]
async fn invoice_report_gains_paid_and_balance_columns() {
    let (app, _d) = app().await;
    let (_issued, iid) = seed_issued_invoice(&app).await;
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/pay"),
        Some(json!({"reference": "half", "amount_minor": 8000})),
    )
    .await;
    let (s, rep) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    assert_eq!(rep["partly_paid"], 1);
    let row = rep["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["revenue_minor"] == 18000)
        .expect("TatuTime row");
    assert_eq!(row["paid_minor"], 8000);
    assert_eq!(row["balance_minor"], 10000);
    let (s2, csv) = json_req(&app, "GET", "/api/invoices/export.csv", None).await;
    assert_eq!(s2, StatusCode::OK);
    let csv = csv.as_str().unwrap();
    assert!(
        csv.contains("paid_minor,balance_minor,write_off_reason"),
        "{csv}"
    );
}

/// #262(8) / QA-08: the range cap means exactly "at most 400 **inclusive**
/// days". It used to compare `to - from` with `> 400`, so a 401-day window
/// (a difference of 400) was accepted. Renamed from
/// `range_query_over_max_days_rejects_with_400` when the boundary moved.
#[tokio::test]
async fn range_query_cap_is_400_inclusive_days() {
    let (app, _d) = app().await;

    // 400 inclusive days: 2025-01-01 .. 2026-02-04 is a difference of 399.
    let (ok, body) = json_req(
        &app,
        "GET",
        "/api/entries?from=2025-01-01&to=2026-02-04",
        None,
    )
    .await;
    assert_eq!(ok, StatusCode::OK, "{body}");

    // 401 inclusive days: one day more (a difference of 400) is refused.
    let (over, body) = json_req(
        &app,
        "GET",
        "/api/entries?from=2025-01-01&to=2026-02-05",
        None,
    )
    .await;
    assert_eq!(over, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_request");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("400"),
        "the refusal must name the cap: {body}"
    );

    // A much wider window is still refused.
    let (status, body) = json_req(
        &app,
        "GET",
        "/api/entries?from=2020-01-01&to=2026-06-01",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// ------------------------------------------------------- pagination (#334) --

/// #334: a page that does not end the matching set says so (`next_cursor`), and
/// following the cursor reaches every row exactly once, in the documented
/// `(date, id)` order. The silent alternative — a short page with no signal —
/// is the failure this contract exists to prevent.
#[tokio::test]
async fn entry_pages_report_more_and_the_cursor_walks_every_row_once() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    // Five entries over three days, two days carrying two of them: the id
    // breaks that tie, and the tie-break is what makes the order total.
    for date in [
        "2026-10-01",
        "2026-10-01",
        "2026-10-02",
        "2026-10-02",
        "2026-10-03",
    ] {
        let (s, body) = json_req(
            &app,
            "POST",
            "/api/entries",
            Some(entry_body(cid, "P1", json!(1), date)),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{body}");
    }

    // The whole set in one page: this page ends it, and says so with null.
    let (s, all) = json_req(
        &app,
        "GET",
        "/api/entries?from=2026-10-01&to=2026-10-03&limit=100",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{all}");
    assert_eq!(
        all["next_cursor"],
        Value::Null,
        "a page that ends the set reports no more"
    );
    let rows = all["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    let every: Vec<String> = rows
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    let dates: Vec<&str> = rows.iter().map(|e| e["date"].as_str().unwrap()).collect();
    assert!(
        dates.windows(2).all(|w| w[0] <= w[1]),
        "pages walk (date, id) ascending; got {dates:?}"
    );

    // Two rows per page: every page but the last must say there is more.
    let mut walked: Vec<String> = Vec::new();
    let mut url = String::from("/api/entries?from=2026-10-01&to=2026-10-03&limit=2");
    let mut pages = 0;
    loop {
        let (s, body) = json_req(&app, "GET", &url, None).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let page = body["entries"].as_array().unwrap();
        assert!(page.len() <= 2, "a page never exceeds 'limit'");
        walked.extend(page.iter().map(|e| e["id"].as_str().unwrap().to_string()));
        pages += 1;
        match body["next_cursor"].as_str() {
            Some(cursor) => {
                assert!(
                    walked.len() < every.len(),
                    "only a truncated page may name a next page"
                );
                let last = walked.last().unwrap();
                assert_ne!(cursor, last, "the cursor is a token, not the row id");
                assert!(
                    !cursor.contains('|'),
                    "the cursor is opaque; the raw (date, id) pair is never exposed"
                );
                url = format!("/api/entries?from=2026-10-01&to=2026-10-03&limit=2&cursor={cursor}");
            }
            None => {
                assert_eq!(walked.len(), every.len(), "the last page ended the set");
                break;
            }
        }
    }
    assert_eq!(
        walked, every,
        "the walk reaches every row exactly once, in the documented order"
    );
    assert_eq!(pages, 3, "five rows at two per page is three pages");
}

/// #334: a `limit` outside the ceiling and a cursor this service never issued
/// are 422s naming the field — deliberately not clamped or ignored, because a
/// quietly shortened page reads as "there was nothing more".
#[tokio::test]
async fn an_out_of_range_limit_and_a_malformed_cursor_are_field_named_422s() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(cid, "P1", json!(1), "2026-10-01")),
    )
    .await;

    for bad in ["1001", "0", "abc", "-1", ""] {
        let (s, body) = json_req(
            &app,
            "GET",
            &format!("/api/entries?date=2026-10-01&limit={bad}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "limit={bad}: {body}");
        assert_eq!(body["error"]["code"], "validation_failed");
        assert_eq!(body["error"]["fields"][0]["field"], "limit", "limit={bad}");
    }

    for bad in ["nonsense", "MTIz"] {
        // "MTIz" is valid base64 that is still not a cursor this service issues:
        // it must not be read as "start over from the first page".
        let (s, body) = json_req(
            &app,
            "GET",
            &format!("/api/entries?date=2026-10-01&cursor={bad}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "cursor={bad}: {body}");
        assert_eq!(body["error"]["code"], "validation_failed");
        assert_eq!(
            body["error"]["fields"][0]["field"], "cursor",
            "cursor={bad}"
        );
    }

    // The ceiling itself is accepted and still reports the set honestly.
    let (ok, body) = json_req(&app, "GET", "/api/entries?date=2026-10-01&limit=1000", None).await;
    assert_eq!(ok, StatusCode::OK, "{body}");
    assert_eq!(body["next_cursor"], Value::Null);

    // An unknown parameter stays tolerated (#100): paging did not make the
    // query strict.
    assert_eq!(
        json_req(
            &app,
            "GET",
            "/api/entries?date=2026-10-01&unrelated=1",
            None
        )
        .await
        .0,
        StatusCode::OK
    );

    // Paging does not relax the 400-day range cap (#262(8)).
    let (wide, body) = json_req(
        &app,
        "GET",
        "/api/entries?from=2020-01-01&to=2026-06-01&limit=10",
        None,
    )
    .await;
    assert_eq!(wide, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_request");
}

/// #350: the entries API reads an archived (cold) day — `GET /api/entries?date=`
/// and `GET /api/entries/{id}` go through the same hot ∪ cold merge the store's
/// other readers use, and #51 visibility is unchanged by a relocation: a member's
/// own archived row is theirs, a sibling's archived row is not.
#[tokio::test]
async fn archived_days_read_through_the_entries_api() {
    use tatu_time::lock::NoLocks;
    use tatu_time::store::Store;

    let day = "2026-08-03";
    let cutoff = jiff::civil::Date::new(2026, 9, 1).unwrap();

    let (app, d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap().to_string();
    new_project(&app, &cid, "P1", json!({})).await;

    // The member's own row and the admin's, on the same day.
    let dana = member_cookie(&app, "dana@test.local", "danapass123").await;
    let (s_mine, mine, _) = raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(entry_body(&cid, "P1", json!(4), day)),
        Some(&dana),
    )
    .await;
    assert_eq!(s_mine, StatusCode::CREATED, "{mine}");
    let mine_id = mine["id"].as_str().unwrap().to_string();
    let (s_theirs, theirs) = json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(&cid, "P1", json!(3), day)),
    )
    .await;
    assert_eq!(s_theirs, StatusCode::CREATED, "{theirs}");
    let theirs_id = theirs["id"].as_str().unwrap().to_string();

    // #349 relocates the whole day; everything below reads the cold copy.
    let store = Store::open(d.path().join("data")).expect("store");
    let report = store
        .archive_entries_before(cutoff, false, &NoLocks)
        .expect("the pass runs");
    assert_eq!(report.days.len(), 1, "{:?}", report.days);

    // By date: the admin sees both archived rows.
    let (s_day, day_list) = json_req(&app, "GET", &format!("/api/entries?date={day}"), None).await;
    assert_eq!(s_day, StatusCode::OK, "{day_list}");
    assert_eq!(
        day_list["entries"].as_array().unwrap().len(),
        2,
        "{day_list}"
    );

    // By id: the archived document is the entry, hours and date included.
    let (s_one, one) = json_req(&app, "GET", &format!("/api/entries/{theirs_id}"), None).await;
    assert_eq!(s_one, StatusCode::OK, "{one}");
    assert_eq!(one["hours"], json!(3));
    assert_eq!(one["date"], day);

    // #51 survives the relocation: the member's own archived row is theirs…
    let (s_own_day, own_day, _) = raw(
        &app.router,
        "GET",
        &format!("/api/entries?date={day}"),
        None,
        Some(&dana),
    )
    .await;
    assert_eq!(s_own_day, StatusCode::OK, "{own_day}");
    assert_eq!(own_day["entries"].as_array().unwrap().len(), 1, "{own_day}");
    assert_eq!(own_day["entries"][0]["id"], mine_id.as_str());
    // …and a sibling's is not, at either granularity — 404, not 403, so existence
    // is not leaked from the cold tree either.
    let (s_sibling, _, _) = raw(
        &app.router,
        "GET",
        &format!("/api/entries/{theirs_id}"),
        None,
        Some(&dana),
    )
    .await;
    assert_eq!(s_sibling, StatusCode::NOT_FOUND);

    // Negative: an id in neither tree is a 404, and a malformed date is refused
    // before any tree is read.
    let (s_missing, _) = json_req(
        &app,
        "GET",
        &format!("/api/entries/{}", uuid::Uuid::new_v4()),
        None,
    )
    .await;
    assert_eq!(s_missing, StatusCode::NOT_FOUND);
    let (s_bad, body) = json_req(&app, "GET", "/api/entries?date=not-a-date", None).await;
    assert_eq!(s_bad, StatusCode::BAD_REQUEST, "{body}");
}

// ---------------------------------------------------------------------------
// #514 — the privacy rule of every report panel (a member sees only their own
// rows, issue #140) plus the money invariants the panels render (#186: money
// never sums across currencies; #511: a revised invoice is counted once).
// Until now the report suite ran as an admin with one EUR customer, so none of
// this had a witness.

#[tokio::test]
async fn invoice_report_splits_one_customers_money_by_currency() {
    // #186's rule has no witness today: one customer can hold invoices in
    // different currencies, and every figure — row revenue, the map, the
    // per-row counts — has to stay per currency.
    let (app, _d) = app().await;
    let customer = new_customer(&app, "Multicurrency", "EUR", 6000).await;
    let cid = customer["id"].as_str().unwrap();

    let (_s, eur) = json_req(
        &app,
        "POST",
        "/api/invoices/manual",
        Some(json!({"customer_id":cid,
          "lines":[{"description":"EUR work","item_kind":"service","quantity_hundredths":100,"unit_price_minor":10000}]})),
    )
    .await;
    let (_s, usd) = json_req(
        &app,
        "POST",
        "/api/invoices/manual",
        Some(json!({"customer_id":cid,"currency":"USD",
          "lines":[{"description":"USD work","item_kind":"service","quantity_hundredths":100,"unit_price_minor":15000}]})),
    )
    .await;
    for id in [eur["id"].as_str().unwrap(), usd["id"].as_str().unwrap()] {
        let (s, issued) = json_req(&app, "POST", &format!("/api/invoices/{id}/issue"), None).await;
        assert_eq!(s, StatusCode::OK, "{issued}");
    }

    let (_s, rep) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "one row per currency, got {rows:?}");
    let eur_row = rows.iter().find(|r| r["currency"] == "EUR").unwrap();
    let usd_row = rows.iter().find(|r| r["currency"] == "USD").unwrap();
    assert_eq!(eur_row["revenue_minor"], 10000, "EUR cents stay EUR");
    assert_eq!(
        usd_row["revenue_minor"], 15000,
        "USD cents never join the EUR row"
    );
    assert_eq!(eur_row["invoices"], 1);
    assert_eq!(usd_row["invoices"], 1);
    assert_eq!(rep["revenue_by_currency"]["EUR"], 10000);
    assert_eq!(rep["revenue_by_currency"]["USD"], 15000);
    assert_eq!(rep["issued"], 2);
}

#[tokio::test]
async fn invoice_report_counts_a_revised_invoice_once() {
    // #511: the panel read `status != Draft`, which kept the superseded original
    // as well as its revision, so the revenue card double-counted (the table
    // below it showed one row) and `issued` counted the pair twice. The whole
    // register carries the revised figure, once.
    let (app, _d) = app().await;
    let customer = new_customer(&app, "Corrections", "EUR", 6000).await;
    let cid = customer["id"].as_str().unwrap();
    let (_s, original) = json_req(
        &app,
        "POST",
        "/api/invoices/manual",
        Some(json!({"customer_id":cid,
          "lines":[{"description":"Work","item_kind":"service","quantity_hundredths":100,"unit_price_minor":10000}]})),
    )
    .await;
    let original_id = original["id"].as_str().unwrap().to_string();
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{original_id}/issue"),
        None,
    )
    .await;

    let (_s, revision) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{original_id}/revise"),
        Some(json!({
            "lines": [{"kind": "fixed", "date": "2026-10-02", "note": "Corrected work",
                       "item_kind": "service", "quantity_hundredths": 100,
                       "unit_price_minor": 12000, "amount_minor": 12000}],
            "status": "issued",
        })),
    )
    .await;
    assert_eq!(
        revision["total_minor"], 12000,
        "the revision carries the corrected figure"
    );

    let (_s, rep) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    assert_eq!(
        rep["revenue_by_currency"]["EUR"], 12000,
        "revised figure, counted once"
    );
    assert_eq!(
        rep["issued"], 1,
        "the superseded original is not a second issued invoice"
    );
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["invoices"], 1);
    assert_eq!(rows[0]["revenue_minor"], 12000);
}

/// #517: the panel's headline card (`revenue_by_currency`) and the status
/// counts are aggregates of the SAME register as the table. A full-year read
/// followed by a narrow one must agree with the rows: an invoice whose period
/// sits outside `[from, to]` leaves the revenue map and the counts too, never
/// only the table.
#[tokio::test]
async fn invoice_report_aggregates_follow_the_requested_window() {
    let (app, _d) = app().await;
    let c = new_customer(&app, "TatuTime", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({"rate_minor": 6000})).await;
    for (day, from, to) in [
        ("2026-03-02", "2026-03-01", "2026-03-07"),
        ("2026-10-02", "2026-10-01", "2026-10-07"),
    ] {
        json_req(
            &app,
            "POST",
            "/api/entries",
            Some(json!({"date":day,"customer_id":cid,"project_code":"P1","hours":3})),
        )
        .await;
        let (_, inv) = json_req(
            &app,
            "POST",
            "/api/invoices",
            Some(json!({"customer_id":cid,"from":from,"to":to})),
        )
        .await;
        json_req(
            &app,
            "POST",
            &format!("/api/invoices/{}/issue", inv["id"].as_str().unwrap()),
            None,
        )
        .await;
    }

    let (s, narrow) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-10-01&to=2026-10-31",
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        narrow["rows"].as_array().unwrap().len(),
        1,
        "the table filters by the window"
    );
    assert_eq!(narrow["issued"], 1, "the status count matches the rows");
    assert_eq!(
        narrow["revenue_by_currency"]["EUR"], 18000,
        "revenue counts only the in-window invoice (3h * 60)"
    );

    // The same store read over the whole year counts both.
    let (_, full) = json_req(
        &app,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
    )
    .await;
    assert_eq!(full["issued"], 2);
    assert_eq!(full["revenue_by_currency"]["EUR"], 36000);
}

#[tokio::test]
async fn report_panels_show_a_member_only_their_own_rows() {
    let (app, _d) = app().await;
    let acme = new_customer(&app, "Acme", "EUR", 6000).await;
    let globex = new_customer(&app, "Globex", "EUR", 7000).await;
    new_project(&app, acme["id"].as_str().unwrap(), "ALPHA", json!({})).await;
    new_project(&app, globex["id"].as_str().unwrap(), "OMEGA", json!({})).await;

    for (email, name) in [
        ("alice@t.local", "AliceOfRecords"),
        ("dana@t.local", "DanaPlots"),
    ] {
        let (s_user, body) = json_req(
            &app,
            "POST",
            "/api/users",
            Some(
                json!({"name": name, "email": email, "password": "memberpass1", "role": "member"}),
            ),
        )
        .await;
        assert_eq!(s_user, StatusCode::CREATED, "{body}");
    }
    let alice = login_cookie(&app.router, "alice@t.local", "memberpass1").await;
    let dana = login_cookie(&app.router, "dana@t.local", "memberpass1").await;

    // Each member books a day against a different customer. Entries belong to
    // whoever booked them (#140), which is what the panels filter on.
    let (s_alice, mine, _) = raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(entry_body(
            acme["id"].as_str().unwrap(),
            "ALPHA",
            json!(3),
            "2026-10-02",
        )),
        Some(&alice),
    )
    .await;
    assert_eq!(s_alice, StatusCode::CREATED, "{mine}");
    let (s_dana, theirs, _) = raw(
        &app.router,
        "POST",
        "/api/entries",
        Some(entry_body(
            globex["id"].as_str().unwrap(),
            "OMEGA",
            json!(4),
            "2026-10-03",
        )),
        Some(&dana),
    )
    .await;
    assert_eq!(s_dana, StatusCode::CREATED, "{theirs}");
    let theirs_id = theirs["id"].as_str().unwrap().to_string();

    // The panels are the privacy surface: Alice never sees Globex, OMEGA or Dana's
    // entry id — in any grouping, and not in the monthly/unbilled panels either.
    // `expect` is what the panel must show Alice; the leaks are what must never
    // appear anywhere in the payload, whatever the grouping.
    for (path, expect) in [
        ("/api/reports/summary?from=2026-10-01&to=2026-10-07", "Acme"),
        (
            "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=project",
            "ALPHA",
        ),
        (
            "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=person",
            "Alice",
        ),
        ("/api/reports/monthly?from=2026-10-01&to=2026-10-31", "Acme"),
        (
            "/api/reports/unbilled?from=2026-10-01&to=2026-10-07",
            "Acme",
        ),
    ] {
        let (status, body, _) = raw(&app.router, "GET", path, None, Some(&alice)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let text = body.to_string();
        assert!(
            text.contains(expect),
            "{path} must still show Alice's own work: {text}"
        );
        for leak in ["Globex", "OMEGA", theirs_id.as_str()] {
            assert!(
                !text.contains(leak),
                "{path} leaked another member's data ({leak}): {text}"
            );
        }
    }

    // Dana sees the mirror image, not Alice's row.
    let (_s, dana_view, _) = raw(
        &app.router,
        "GET",
        "/api/reports/summary?from=2026-10-01&to=2026-10-07&group=project",
        None,
        Some(&dana),
    )
    .await;
    let text = dana_view.to_string();
    assert!(text.contains("OMEGA"), "{text}");
    assert!(!text.contains("ALPHA"), "{text}");
}

#[tokio::test]
async fn invoice_panels_never_show_a_member_the_whole_register() {
    // Issue #514 claimed `/api/invoices/report`, `/summary` and `export.csv`
    // answer a member with the whole register. They do not: all three live in
    // the admin sub-router behind `require_admin` (router.rs). The handlers
    // themselves carry no actor gate because the route layer already does —
    // this test is the witness that the layer stays where it is.
    let (app, _d) = app().await;
    let alice = member_cookie(&app, "alice@t.local", "memberpass1").await;
    for path in [
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        "/api/invoices/summary?from=2026-01-01&to=2026-12-31",
        "/api/invoices/export.csv",
    ] {
        let (status, body, _) = raw(&app.router, "GET", path, None, Some(&alice)).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "member must not read {path}: {body}"
        );
    }
    // An administrator still can: the gate is the role, not the panel.
    let (status, _, _) = raw(
        &app.router,
        "GET",
        "/api/invoices/report?from=2026-01-01&to=2026-12-31",
        None,
        Some(&login_cookie(&app.router, ADMIN_EMAIL, ADMIN_PW).await),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

// ---------------------------------------------------------------- #637 ---

/// The documented aging boundaries, mirrored here so the contract test checks
/// the payload against the spec instead of against the implementation.
fn bucket_of_days(days: i64) -> &'static str {
    if days <= 0 {
        "not_due"
    } else if days <= 30 {
        "d1_30"
    } else if days <= 60 {
        "d31_60"
    } else if days <= 90 {
        "d61_90"
    } else {
        "d90_plus"
    }
}

#[tokio::test]
async fn receivables_report_ages_open_balances_as_of_today() {
    let today = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let (app, _d) = app().await;

    // A terms-less org template is what a legacy install holds: without it the
    // seeded net_30 default would make every freshly issued invoice not-yet
    // due, and the overdue side of the report could not be tested (#116).
    let (s, _) = json_req(
        &app,
        "PUT",
        "/api/admin/invoice-template",
        Some(json!({"subject":"","body":"","footer":"","payment_terms":null})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Late Co: legacy net-14 from period_to → due 2026-10-21, in the past.
    let late = new_customer(&app, "Late Co", "EUR", 6000).await;
    let late_id = late["id"].as_str().unwrap();
    new_project(&app, late_id, "P1", json!({"rate_minor": 6000})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(late_id, "P1", json!(3), "2026-10-02")),
    )
    .await;
    let (_, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":late_id,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let late_inv = inv["id"].as_str().unwrap().to_string();
    let (s, issued) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{late_inv}/issue"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{issued}");
    assert_eq!(issued["total_minor"], 18000);
    assert_eq!(issued["due_date"], "2026-10-21");
    // Half settled: the BALANCE, not the total, is the receivable (#114).
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{late_inv}/pay"),
        Some(json!({"reference":"half","amount_minor":8000})),
    )
    .await;

    // Upfront Co: upon_receipt terms → due at issue, i.e. today → not due.
    let (s, upfront) = json_req(
        &app,
        "POST",
        "/api/customers",
        Some(
            json!({"name":"Upfront Co","currency":"USD","default_rate_minor":5000,
                    "payment_terms":{"kind":"upon_receipt"}}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{upfront}");
    let upfront_id = upfront["id"].as_str().unwrap();
    new_project(
        &app,
        upfront_id,
        "P1",
        json!({"rate_minor": 5000, "currency": "USD"}),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(upfront_id, "P1", json!(2), "2026-10-03")),
    )
    .await;
    let (_, inv2) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":upfront_id,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let (s, issued2) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{}/issue", inv2["id"].as_str().unwrap()),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{issued2}");
    assert_eq!(issued2["due_date"], today.to_string());

    // Drafty Co: a draft is not billable yet and never joins the report.
    let drafty = new_customer(&app, "Drafty Co", "EUR", 6000).await;
    let drafty_id = drafty["id"].as_str().unwrap();
    new_project(&app, drafty_id, "P1", json!({"rate_minor": 6000})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(entry_body(drafty_id, "P1", json!(1), "2026-10-04")),
    )
    .await;
    json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":drafty_id,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;

    let (s, rep) = json_req(&app, "GET", "/api/reports/receivables", None).await;
    assert_eq!(s, StatusCode::OK, "{rep}");
    assert_eq!(rep["as_of"], today.to_string());

    // Two rows: one per (customer, currency); the draft's customer is absent.
    let rows = rep["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rep}");
    assert!(rows.iter().all(|r| r["label"] != "Drafty Co"));
    let late_row = rows.iter().find(|r| r["label"] == "Late Co").unwrap();
    assert_eq!(late_row["currency"], "EUR");
    assert_eq!(late_row["outstanding_minor"], 10000); // 18000 - 8000 partial
    assert_eq!(late_row["invoice_count"], 1);
    let upfront_row = rows.iter().find(|r| r["label"] == "Upfront Co").unwrap();
    assert_eq!(upfront_row["currency"], "USD");
    assert_eq!(upfront_row["outstanding_minor"], 10000); // 2h * 50.00
    assert_eq!(upfront_row["invoice_count"], 1);

    // The drill-down: most overdue first, and every figure agrees with the
    // day count between the due date and today.
    let invoices = rep["invoices"].as_array().unwrap();
    assert_eq!(invoices.len(), 2, "{rep}");
    assert!(invoices.iter().all(|i| i["label"] != "Drafty Co"));
    assert_eq!(invoices[0]["label"], "Late Co");
    assert_eq!(invoices[0]["number"], "INV-0001");
    let due =
        jiff::civil::Date::strptime("%Y-%m-%d", invoices[0]["due_date"].as_str().unwrap()).unwrap();
    let days = i64::from((today - due).get_days());
    assert!(
        days > 0,
        "a 2026-10-21 due date must be overdue at run time"
    );
    assert_eq!(invoices[0]["days_overdue"], days);
    assert_eq!(invoices[0]["bucket"], bucket_of_days(days));
    assert_eq!(invoices[0]["balance_minor"], 10000);
    assert!(invoices[0]["issued_at"].is_string());
    assert_eq!(invoices[1]["label"], "Upfront Co");
    assert_eq!(invoices[1]["days_overdue"], 0);
    assert_eq!(invoices[1]["bucket"], "not_due");
    assert_eq!(invoices[1]["due_date"], today.to_string());
    assert_eq!(invoices[1]["balance_minor"], 10000);

    // Totals stay per currency (#186) and reconcile with the dashboard
    // summary's outstanding map (#114).
    let totals = rep["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 2, "{rep}");
    let eur = totals.iter().find(|t| t["currency"] == "EUR").unwrap();
    let usd = totals.iter().find(|t| t["currency"] == "USD").unwrap();
    assert_eq!(eur["amount_minor"], 10000);
    assert_eq!(usd["amount_minor"], 10000);
    let (s, summary) = json_req(&app, "GET", "/api/invoices/summary", None).await;
    assert_eq!(s, StatusCode::OK, "{summary}");
    assert_eq!(
        summary["outstanding"].as_object().unwrap().len(),
        totals.len(),
        "every outstanding currency has a receivables total: {summary}"
    );
    for total in totals {
        assert_eq!(
            total["amount_minor"],
            summary["outstanding"][total["currency"].as_str().unwrap()],
            "{} must agree with the dashboard outstanding",
            total["currency"]
        );
    }

    // Anonymous is refused before any data is read.
    let (status, _) = anon_req(&app, "GET", "/api/reports/receivables", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
