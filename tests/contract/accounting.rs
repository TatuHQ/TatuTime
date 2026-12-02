use crate::support::*;

use axum::http::StatusCode;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use tatu_time::store::Store;

/// Stub transport for accounting tests: returns deterministic ids, optionally
/// fails the first N posts to exercise the recorded-failure path.
struct StubTransport {
    posts: std::sync::Mutex<Vec<(String, Value)>>,
    fail_first: usize,
    /// How many of the first *payment* posts fail (invoice posts unaffected).
    fail_payment_first: usize,
    /// Widens the window a concurrent sync could slip through (#512).
    delay_ms: u64,
}

impl tatu_time::accounting::Transport for StubTransport {
    fn post(&self, path: &str, body: Value) -> Result<String, tatu_time::accounting::SyncError> {
        if self.delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(self.delay_ms));
        }
        let mut posts = self.posts.lock().unwrap();
        posts.push((path.to_string(), body));
        let payments = posts.iter().filter(|(p, _)| p == "payment").count();
        if posts.len() <= self.fail_first
            || (path == "payment" && payments <= self.fail_payment_first)
        {
            return Err(tatu_time::accounting::SyncError::Transport(
                "stub offline".into(),
            ));
        }
        Ok(format!("remote-{path}-{}", posts.len()))
    }
}

#[tokio::test]
async fn accounting_sync_idempotent_with_visible_status() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("data")).unwrap();
    let t = Arc::new(StubTransport {
        posts: std::sync::Mutex::new(vec![]),
        fail_first: 0,
        fail_payment_first: 0,
        delay_ms: 0,
    });
    let qbo: Arc<dyn tatu_time::accounting::AccountingSync> =
        Arc::new(tatu_time::accounting::QboProvider::new(t.clone()));
    let registry = tatu_time::accounting::AccountingRegistry::new(vec![qbo]);
    let app = Client::with_accounting(store, registry).await;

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
    let (_s, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let iid = inv["id"].as_str().unwrap();

    // Draft -> 409.
    let (sd, _) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(sd, StatusCode::CONFLICT);

    json_req(&app, "POST", &format!("/api/invoices/{iid}/issue"), None).await;

    // Unknown provider -> 400.
    let (su, _) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"sage"})),
    )
    .await;
    assert_eq!(su, StatusCode::BAD_REQUEST);

    // Sync -> synced record with a remote id; the doc went to "invoice".
    let (ss, body) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(ss, StatusCode::OK, "{body}");
    assert_eq!(body["record"]["status"], "synced");
    assert!(
        body["record"]["remote_id"]
            .as_str()
            .unwrap()
            .starts_with("remote-invoice")
    );

    // Idempotent: a second sync is a no-op (no duplicate post).
    let posts_before = t.posts.lock().unwrap().len();
    let (s2, b2) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["noop"], true);
    assert_eq!(t.posts.lock().unwrap().len(), posts_before);

    // Visible status lists the record + enabled providers.
    let (sv, status) = json_req(&app, "GET", "/api/sync/accounting", None).await;
    assert_eq!(sv, StatusCode::OK);
    assert_eq!(status["providers"].as_array().unwrap(), &vec![json!("qbo")]);
    assert_eq!(status["records"].as_array().unwrap().len(), 1);

    // Paying then syncing pushes invoice AND payment documents.
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/pay"),
        Some(json!({"reference":"bank-transfer"})),
    )
    .await;
    let (_s3, b3) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    // Paid after sync -> the next sync pushes the PAYMENT against the remote
    // invoice (not a no-op), then later syncs are no-ops again.
    assert_eq!(b3["record"]["kind"], "payment", "{b3}");
    assert_eq!(b3["record"]["status"], "synced", "{b3}");
    {
        let posts = t.posts.lock().unwrap();
        assert_eq!(posts[posts.len() - 1].0, "payment");
    }
    let (_s4, b4) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(b4["noop"], true, "{b4}");
}

#[tokio::test]
async fn accounting_sync_failure_is_recorded_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("data")).unwrap();
    let t = Arc::new(StubTransport {
        posts: std::sync::Mutex::new(vec![]),
        fail_first: 1, // first post fails, retry succeeds
        fail_payment_first: 0,
        delay_ms: 0,
    });
    let qbo: Arc<dyn tatu_time::accounting::AccountingSync> =
        Arc::new(tatu_time::accounting::QboProvider::new(t.clone()));
    let app = Client::with_accounting(
        store,
        tatu_time::accounting::AccountingRegistry::new(vec![qbo]),
    )
    .await;

    let c = new_customer(&app, "GLOBEX", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
    )
    .await;
    let (_s, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let iid = inv["id"].as_str().unwrap().to_string();
    json_req(&app, "POST", &format!("/api/invoices/{iid}/issue"), None).await;

    // First sync fails at the transport -> 200 with a recorded failure.
    let (sf, body) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(sf, StatusCode::OK, "{body}");
    assert_eq!(body["failed"], true);
    assert_eq!(body["record"]["status"], "failed");
    // #190: the persisted/serialised error is a stable marker; the raw
    // transport text ("stub offline") stays in the server log only.
    assert_eq!(body["record"]["error"], "sync failed (see server log)");
    let (_sv, st) = json_req(&app, "GET", "/api/sync/accounting", None).await;
    assert!(
        !st.to_string().contains("stub offline"),
        "sync_status must not echo provider detail: {st}"
    );

    // Retry (second post succeeds) -> synced. The failed record is not
    // short-circuited (only synced records are).
    let (sr, body2) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    assert_eq!(sr, StatusCode::OK);
    assert_eq!(body2["record"]["status"], "synced", "{body2}");
    assert!(
        body2["record"]["remote_id"]
            .as_str()
            .unwrap()
            .starts_with("remote-invoice")
    );
}

#[tokio::test]
async fn concurrent_syncs_post_once_per_invoice_and_provider() {
    // #512: two syncs racing the same invoice both saw "no synced record" and
    // both pushed. The lease makes the read-push-record sequence single-flight:
    // the loser gets 409 and the provider sees exactly one post.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("data")).unwrap();
    let t = Arc::new(StubTransport {
        posts: std::sync::Mutex::new(vec![]),
        fail_first: 0,
        fail_payment_first: 0,
        delay_ms: 120, // hold the winner inside the push long enough to race
    });
    let qbo: Arc<dyn tatu_time::accounting::AccountingSync> =
        Arc::new(tatu_time::accounting::QboProvider::new(t.clone()));
    let app = Client::with_accounting(
        store,
        tatu_time::accounting::AccountingRegistry::new(vec![qbo]),
    )
    .await;

    let c = new_customer(&app, "Racer", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
    )
    .await;
    let (_s, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let iid = inv["id"].as_str().unwrap().to_string();
    json_req(&app, "POST", &format!("/api/invoices/{iid}/issue"), None).await;

    let path = format!("/api/invoices/{iid}/sync");
    let (first, second) = tokio::join!(
        json_req(&app, "POST", &path, Some(json!({"provider":"qbo"}))),
        json_req(&app, "POST", &path, Some(json!({"provider":"qbo"}))),
    );
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CONFLICT],
        "one sync wins, the other is refused while the lease is held"
    );
    assert_eq!(
        t.posts.lock().unwrap().len(),
        1,
        "the provider received exactly one post"
    );

    // The lease is released on the way out: a later sync works normally.
    let (_s, again) = json_req(&app, "POST", &path, Some(json!({"provider":"qbo"}))).await;
    assert_eq!(again["noop"], true);
}

#[tokio::test]
async fn a_payment_retry_carries_the_same_idempotency_key() {
    // #512: a remote success followed by a lost local record re-posts on
    // retry. The second delivery must be recognisable as the same payment, so
    // the provider can dedupe it instead of posting the money twice.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("data")).unwrap();
    let t = Arc::new(StubTransport {
        posts: std::sync::Mutex::new(vec![]),
        fail_first: 0,
        fail_payment_first: 1, // the first payment push fails, the retry works
        delay_ms: 0,
    });
    let qbo: Arc<dyn tatu_time::accounting::AccountingSync> =
        Arc::new(tatu_time::accounting::QboProvider::new(t.clone()));
    let app = Client::with_accounting(
        store,
        tatu_time::accounting::AccountingRegistry::new(vec![qbo]),
    )
    .await;

    let c = new_customer(&app, "Retry", "EUR", 6000).await;
    let cid = c["id"].as_str().unwrap();
    new_project(&app, cid, "P1", json!({})).await;
    json_req(
        &app,
        "POST",
        "/api/entries",
        Some(json!({"date":"2026-10-02","customer_id":cid,"project_code":"P1","hours":2})),
    )
    .await;
    let (_s, inv) = json_req(
        &app,
        "POST",
        "/api/invoices",
        Some(json!({"customer_id":cid,"from":"2026-10-01","to":"2026-10-07"})),
    )
    .await;
    let iid = inv["id"].as_str().unwrap().to_string();
    json_req(&app, "POST", &format!("/api/invoices/{iid}/issue"), None).await;
    json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/sync"),
        Some(json!({"provider":"qbo"})),
    )
    .await;
    let (_s, invoice) = json_req(&app, "GET", &format!("/api/invoices/{iid}"), None).await;
    let number = invoice["number"].as_str().unwrap().to_string();
    let (_s, paid) = json_req(
        &app,
        "POST",
        &format!("/api/invoices/{iid}/pay"),
        Some(json!({"reference":"bank-transfer"})),
    )
    .await;
    let payment_id = paid["payments"][0]["id"].as_str().unwrap().to_string();

    let path = format!("/api/invoices/{iid}/sync");
    let (s_fail, failed) = json_req(&app, "POST", &path, Some(json!({"provider":"qbo"}))).await;
    assert_eq!(s_fail, StatusCode::OK, "{failed}");
    assert_eq!(failed["record"]["status"], "failed", "{failed}");
    let (s_ok, synced) = json_req(&app, "POST", &path, Some(json!({"provider":"qbo"}))).await;
    assert_eq!(s_ok, StatusCode::OK, "{synced}");
    assert_eq!(synced["record"]["status"], "synced", "{synced}");

    let keys: Vec<String> = t
        .posts
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "payment")
        .map(|(_, body)| body["synchronized_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        keys.len(),
        2,
        "the failed push and the retry both reached the stub"
    );
    assert_eq!(
        keys[0], keys[1],
        "a retry of the same payment must carry the same idempotency key"
    );
    assert_eq!(
        keys[0],
        tatu_time::accounting::payment_key(
            "qbo",
            &number,
            &payment_id,
            paid["payments"][0]["amount_minor"].as_u64().unwrap(),
            paid["payments"][0]["reference"].as_str().unwrap(),
        ),
        "the key is derived from the invoice number and the ledger payment id"
    );
}
