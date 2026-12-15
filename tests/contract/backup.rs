//! Settings → Backup (#new): the three schedule knobs, the reported time zone
//! and the manual ZIP writer. The archive layout is the restore contract:
//! data files at the ZIP root, so extracting into the data directory restores
//! the installation.

use crate::support::*;

use axum::http::StatusCode;
use serde_json::json;
use std::io::Read;

fn zip_names(path: &std::path::Path) -> Vec<String> {
    let mut archive =
        zip::ZipArchive::new(std::fs::File::open(path).expect("open zip")).expect("zip");
    (0..archive.len())
        .map(|index| {
            archive
                .by_index(index)
                .expect("zip entry")
                .name()
                .expect("entry name")
                .to_string()
        })
        .collect()
}

#[tokio::test]
async fn backup_settings_report_defaults_and_the_server_timezone() {
    let (client, _dir) = app().await;
    let (status, body) = json_req(&client, "GET", "/api/admin/backup", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["cadence"], "daily");
    assert_eq!(body["time"], "02:00");
    assert_eq!(body["next_run"], serde_json::Value::Null);
    assert!(body["last_backup"].is_null());
    assert_eq!(body["backups"].as_array().unwrap().len(), 0);
    // The server always names the zone it schedules in.
    let zone = body["timezone"]["label"].as_str().expect("timezone label");
    assert!(
        zone == "UTC" || zone.starts_with("UTC+") || zone.starts_with("UTC-"),
        "unexpected time zone label: {zone}"
    );
    assert!(body["timezone"]["offset_minutes"].is_i64());
}

#[tokio::test]
async fn backup_settings_reject_invalid_values_without_persisting() {
    let (client, _dir) = app().await;
    for (payload, field) in [
        (
            json!({"enabled": true, "cadence": "hourly", "time": "02:00"}),
            "backup_cadence",
        ),
        (
            json!({"enabled": true, "cadence": "daily", "time": "25:00"}),
            "backup_time",
        ),
        (
            json!({"enabled": true, "cadence": "daily", "time": "2pm"}),
            "backup_time",
        ),
    ] {
        let (status, body) = json_req(&client, "PUT", "/api/admin/backup", Some(payload)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"]["fields"][0]["field"], field, "{body}");
    }
    // Nothing was persisted: the defaults still describe the schedule.
    let (_, body) = json_req(&client, "GET", "/api/admin/backup", None).await;
    assert_eq!(body["enabled"], false);
    assert_eq!(body["cadence"], "daily");
    assert_eq!(body["time"], "02:00");

    let (status, body) = json_req(
        &client,
        "PUT",
        "/api/admin/backup",
        Some(json!({"enabled": true, "cadence": "weekly", "time": "3:30"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["cadence"], "weekly");
    assert_eq!(body["time"], "03:30", "the stored time is zero-padded");
    assert!(
        body["next_run"].is_string(),
        "enabled backups name the next run"
    );
    assert!(
        body["next_run_local"]
            .as_str()
            .is_some_and(|label| label.len() == 16 && label.contains(' ')),
        "the next run is also labelled in the server zone"
    );
}

#[tokio::test]
async fn manual_backup_writes_a_timestamped_company_zip() {
    let (client, dir) = app().await;
    let (status, body) = json_req(
        &client,
        "PUT",
        "/api/admin/org",
        Some(json!({"name": "Capyabara Solutions Ltda"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    new_customer(&client, "Acme", "EUR", 6000).await;

    let (status, created) = json_req(&client, "POST", "/api/admin/backup/run", None).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let name = created["file_name"].as_str().expect("file name");
    assert!(
        name.contains("_tatutime-backup_capyabarasolutionsltda.zip"),
        "company name and marker in {name}"
    );
    assert!(name.ends_with(".zip"));
    assert!(created["size_bytes"].as_u64().unwrap() > 0);

    let path = dir.path().join("Backup").join(name);
    assert!(path.is_file(), "backup lives in the sibling Backup folder");
    let names = zip_names(&path);
    assert!(
        names.iter().any(|entry| entry.starts_with("users/")),
        "the user store is in the archive: {names:?}"
    );
    assert!(
        names.iter().any(|entry| entry.starts_with("customers/")),
        "customer documents are in the archive: {names:?}"
    );
    assert!(
        names.iter().any(|entry| entry == "org_profile.json"),
        "singleton documents are at the archive root: {names:?}"
    );
    assert!(
        !names.iter().any(|entry| entry.starts_with("Data/")),
        "files sit at the root so restoring means extracting into the data dir: {names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|entry| entry.ends_with(".tmp") || entry.ends_with(".lock")),
        "transient artefacts are never archived: {names:?}"
    );

    // The plaintext archive is restorable by hand, so it really is a ZIP.
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
    let mut config = String::new();
    archive
        .by_name("org_profile.json")
        .unwrap()
        .read_to_string(&mut config)
        .unwrap();
    assert!(config.contains("Capyabara Solutions Ltda"));

    // The status now reports the stored file and a last-backup timestamp.
    let (status, body) = json_req(&client, "GET", "/api/admin/backup", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["backups"].as_array().unwrap().len(), 1);
    assert_eq!(body["last_backup"]["file_name"], name);
}

#[tokio::test]
async fn backup_is_admin_only() {
    let (client, _dir) = app().await;
    let cookie = member_cookie(&client, "member@test.local", "supersecret1").await;
    for (method, path) in [
        ("GET", "/api/admin/backup"),
        ("PUT", "/api/admin/backup"),
        ("POST", "/api/admin/backup/run"),
    ] {
        let body = (method == "PUT")
            .then(|| json!({"enabled": false, "cadence": "daily", "time": "02:00"}));
        let (status, _body, _) = raw(&client.router, method, path, body, Some(&cookie)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

/// #614: the in-app ZIP carries a sha256 `manifest.json` as its FIRST entry,
/// the library verifier accepts it, and the operator CLI (`--verify`) checks
/// it without serving — exiting non-zero on a corrupt archive.
#[tokio::test]
async fn backup_archive_carries_a_verifiable_manifest() {
    let (client, dir) = app().await;
    new_customer(&client, "Acme", "EUR", 6000).await;
    let (status, created) = json_req(&client, "POST", "/api/admin/backup/run", None).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let name = created["file_name"].as_str().expect("file name");
    let path = dir.path().join("Backup").join(name);
    assert!(path.is_file());

    // The manifest is the first entry and describes the archive's files.
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
    let mut first = archive.by_index(0).unwrap();
    assert_eq!(first.name().unwrap(), "manifest.json");
    let mut bytes = Vec::new();
    first.read_to_end(&mut bytes).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(manifest["app"], "tatu-time");
    let files = manifest["files"].as_array().expect("files list");
    assert!(
        files.iter().any(|f| f["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("customers/"))),
        "the manifest lists the archived files: {files:?}"
    );

    // The library verifier accepts the fresh archive.
    let verified = tatu_time::backup::verify(&path).expect("archive verifies");
    assert!(verified >= 1);

    // The operator CLI checks it too, without starting a server.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tatu-time"))
        .arg("--verify")
        .arg(&path)
        .output()
        .expect("spawn tatu-time --verify");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("verified"), "{stdout}");

    // A truncated archive fails the CLI with a non-zero exit.
    let truncated = dir.path().join("Backup").join("truncated.zip");
    let all = std::fs::read(&path).unwrap();
    std::fs::write(&truncated, &all[..all.len() / 2]).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tatu-time"))
        .arg("--verify")
        .arg(&truncated)
        .output()
        .expect("spawn tatu-time --verify");
    assert!(!out.status.success(), "truncated archive must fail");
}

/// #613: the operator CLI restore, end to end. A live server — simulated by
/// holding `.server.lock` from this process, exactly like the server does for
/// its whole lifetime — must make `--restore` fail with the data dir
/// untouched; once the server is gone, `--restore --force` replaces the data
/// dir exactly with the archive (stale files do not survive) and leaves no
/// stray staging folder beside it.
#[test]
fn cli_restore_refuses_a_live_server_then_replaces_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("users.json"), b"fresh").unwrap();
    let archive = dir.path().join("out.tar.gz");
    tatu_time::backup::create(&data, &archive).unwrap();

    // The "live server": `.server.lock` held for the duration.
    let server = tatu_time::acquire_server_lock(&data).expect("server lock");
    let refused = std::process::Command::new(env!("CARGO_BIN_EXE_tatu-time"))
        .arg("--restore")
        .arg(&archive)
        .arg("--force")
        .env("TATU_DATA_DIR", &data)
        .output()
        .expect("run the CLI");
    assert!(
        !refused.status.success(),
        "a live server must be refused: {}",
        String::from_utf8_lossy(&refused.stdout)
    );
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        message.contains("server"),
        "the refusal names the server: {message}"
    );
    assert!(
        data.join("users.json").is_file(),
        "the refused restore touched nothing"
    );
    drop(server);

    // The server stopped: a stale file the archive does not carry must not
    // survive the restore.
    std::fs::write(data.join("stale.json"), b"stale").unwrap();
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_tatu-time"))
        .arg("--restore")
        .arg(&archive)
        .arg("--force")
        .env("TATU_DATA_DIR", &data)
        .output()
        .expect("run the CLI");
    assert!(
        done.status.success(),
        "the restore proceeds once the server is stopped: {}",
        String::from_utf8_lossy(&done.stderr)
    );
    assert_eq!(std::fs::read(data.join("users.json")).unwrap(), b"fresh");
    assert!(
        !data.join("stale.json").exists(),
        "--force replaces the data dir exactly with the archive"
    );
    assert!(
        !dir.path().join(".data.restoring").exists()
            && !dir.path().join(".data.restoring.old").exists(),
        "no stray staging or old tree beside the data dir"
    );
}
