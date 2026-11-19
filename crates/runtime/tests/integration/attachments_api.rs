//! `POST`, `GET` and `DELETE /api/attachments`, and orphan purges.

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::attachments::{ATTACHMENT_MAX_BYTES, ORPHAN_ATTACHMENT_MAX_AGE_SECS};
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::Value;
use tower::ServiceExt;

use crate::images::{self, GIF87, GIF89, JPEG, PNG, WEBP};

/// Every API error is `{"error": <code>, "detail": <words>}`, nothing more.
fn assert_api_error(body: &Value, code: &str) {
    let keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    assert_eq!(keys, ["detail", "error"], "{body}");
    assert_eq!(body["error"], code, "{body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "{body}"
    );
}
fn temp_dir(label: &str) -> PathBuf {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-attachments-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_store(dir: &std::path::Path) -> SqliteStore {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    store
}

fn app(dir: &std::path::Path) -> axum::Router {
    store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        open_store(dir),
    ))
}

async fn upload(app: &axum::Router, bytes: Vec<u8>, content_type: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/attachments")
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(bytes))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, json)
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

fn padded(prefix: &[u8], len: usize) -> Vec<u8> {
    let mut bytes = prefix.to_vec();
    bytes.resize(len, 0x42);
    bytes
}

#[tokio::test]
async fn each_supported_format_is_accepted_by_magic_bytes() {
    let dir = temp_dir("formats");
    let app = app(&dir);
    for (bytes, mime) in [
        (PNG.as_slice(), "image/png"),
        (JPEG.as_slice(), "image/jpeg"),
        (GIF87.as_slice(), "image/gif"),
        (GIF89.as_slice(), "image/gif"),
        (WEBP.as_slice(), "image/webp"),
    ] {
        // The header lies on purpose: detection uses the bytes.
        let (status, json) = upload(&app, bytes.to_vec(), "application/octet-stream").await;
        assert_eq!(status, StatusCode::CREATED, "{mime}: {json}");
        assert_eq!(json["mime"], mime);
        assert_eq!(json["bytes"], bytes.len());
        let id = json["id"].as_str().unwrap();
        assert!(id.starts_with("att_") && id.len() == 30, "{id}");
        let stored = dir.join("attachments").join(id);
        assert_eq!(std::fs::read(&stored).unwrap(), bytes);
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.join("attachments"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp files must be renamed away");
}

#[tokio::test]
async fn non_images_are_415_whatever_the_header_says() {
    let dir = temp_dir("415");
    let app = app(&dir);
    let fake_png = b"\x89PNG but this is just text".to_vec();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#.to_vec();
    let wav = b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0".to_vec();
    let avi = b"RIFF\x24\0\0\0AVI LIST\0\0\0\0".to_vec();
    for (bytes, ct) in [
        (fake_png, "image/png"),
        (svg, "image/svg+xml"),
        (wav, "audio/wav"),
        (avi, "video/x-msvideo"),
        (b"RIFF\0\0".to_vec(), "image/webp"),
    ] {
        let (status, json) = upload(&app, bytes, ct).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{ct}");
        assert_api_error(&json, "unsupported_image_type");
    }
}

#[tokio::test]
async fn size_cap_is_5_mib_with_json_413_and_route_limit_overrides_global_2_mib() {
    let dir = temp_dir("413");
    let app = app(&dir);

    let (status, json) = upload(&app, padded(PNG.as_slice(), 4 * 1024 * 1024), "image/png").await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "4 MiB is above the 2 MiB /api limit: {json}"
    );

    let (status, json) = upload(
        &app,
        padded(PNG.as_slice(), ATTACHMENT_MAX_BYTES),
        "image/png",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "exactly 5 MiB: {json}");
    assert_eq!(json["bytes"], ATTACHMENT_MAX_BYTES);

    let (status, json) = upload(
        &app,
        padded(PNG.as_slice(), ATTACHMENT_MAX_BYTES + 1),
        "image/png",
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_api_error(&json, "image_too_large");

    // Beyond the route's own body limit: still our JSON code, not a bare axum error.
    let (status, json) = upload(&app, padded(PNG.as_slice(), 8 * 1024 * 1024), "image/png").await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_api_error(&json, "image_too_large");
}

#[tokio::test]
async fn turns_route_keeps_the_2_mib_limit() {
    let dir = temp_dir("turns-limit");
    let app = app(&dir);
    let big = format!(
        r#"{{"agent_id":"a","message":"{}"}}"#,
        "x".repeat(3 * 1024 * 1024)
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(big))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "payload_too_large");
    assert!(
        json.get("user_message_id").is_none(),
        "4xx on /api/turns: {json}"
    );
}

#[tokio::test]
async fn get_serves_bytes_with_cache_and_safety_headers() {
    let dir = temp_dir("get");
    let app = app(&dir);
    let (_, json) = upload(&app, JPEG.to_vec(), "image/png").await;
    let id = json["id"].as_str().unwrap();

    let response = get(&app, &format!("/api/attachments/{id}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let h = response.headers();
    assert_eq!(h[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(
        h[header::CACHE_CONTROL],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(h[header::CONTENT_DISPOSITION], "inline");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], JPEG.as_slice());

    for unknown in [
        "/api/attachments/att_01ARZ3NDEKTSV4RRFFQ69G5FAV",
        "/api/attachments/nope",
    ] {
        let response = get(&app, unknown).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{unknown}");
    }
}

#[test]
fn startup_purge_removes_old_orphans_and_strays_but_never_linked_attachments() {
    let dir = temp_dir("purge");
    let store = open_store(&dir);
    let files = store.attachments_dir();
    std::fs::create_dir_all(&files).unwrap();
    let thread = {
        let agent = store.create_agent("Ada").unwrap();
        store.create_thread(&agent.id).unwrap()
    };
    let message = store
        .append_message(&thread.id, MessageRole::User, "look")
        .unwrap();
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    let old = "1000.000000000Z";
    for (id, message_id) in [
        ("att_OLDORPHAN0000000000000000", None),
        ("att_OLDLINKED0000000000000000", Some(message.id.as_str())),
    ] {
        std::fs::write(files.join(id), PNG.as_slice()).unwrap();
        conn.execute(
            "INSERT INTO message_attachments (id, message_id, mime, bytes, position, created_at) VALUES (?1, ?2, 'image/png', 4, 0, ?3)",
            rusqlite::params![id, message_id, old],
        )
        .unwrap();
    }
    store
        .insert_attachment("att_FRESHORPHAN00000000000000", "image/png", 4)
        .unwrap();
    std::fs::write(files.join("att_FRESHORPHAN00000000000000"), PNG.as_slice()).unwrap();
    // A stray file whose row cascaded away long ago.
    let stray = files.join("att_STRAY000000000000000000000");
    std::fs::write(&stray, PNG.as_slice()).unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
    std::fs::File::options()
        .write(true)
        .open(&stray)
        .unwrap()
        .set_modified(past)
        .unwrap();

    let report = store
        .purge_orphan_attachments(ORPHAN_ATTACHMENT_MAX_AGE_SECS)
        .unwrap();
    assert_eq!(report.rows, 1);
    assert_eq!(report.stray_files, 1);
    assert!(
        store
            .get_attachment("att_OLDORPHAN0000000000000000")
            .unwrap()
            .is_none()
    );
    assert!(!files.join("att_OLDORPHAN0000000000000000").exists());
    assert!(!stray.exists());
    assert!(
        store
            .get_attachment("att_OLDLINKED0000000000000000")
            .unwrap()
            .is_some()
    );
    assert!(files.join("att_OLDLINKED0000000000000000").exists());
    assert!(
        store
            .get_attachment("att_FRESHORPHAN00000000000000")
            .unwrap()
            .is_some()
    );
    assert!(files.join("att_FRESHORPHAN00000000000000").exists());
}

#[test]
fn deleting_a_message_never_leaves_attachments_linked_to_it() {
    let dir = temp_dir("cascade");
    let store = open_store(&dir);
    let agent = store.create_agent("Ada").unwrap();
    let thread = store.find_or_create_agent_owned_thread(&agent.id).unwrap();
    let user = store
        .append_user_turn_message_for_agent(&agent.id, &thread.id, "hi")
        .unwrap();
    store
        .insert_attachment("att_REFUSED00000000000000000", "image/png", 4)
        .unwrap();
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute(
        "UPDATE message_attachments SET message_id = ?1, position = 0",
        [&user.id],
    )
    .unwrap();
    store
        .delete_user_turn_message_for_agent(&agent.id, &thread.id, &user.id)
        .unwrap();
    let row = store
        .get_attachment("att_REFUSED00000000000000000")
        .unwrap()
        .expect("kept as an orphan");
    assert_eq!(row.message_id, None);
    assert_eq!(row.position, None);
}

async fn delete(app: &axum::Router, uri: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn delete_removes_an_unsent_upload_but_never_a_sent_one() {
    let dir = temp_dir("delete-route");
    let store = open_store(&dir);
    let agent = store.create_agent("Ada").unwrap();
    let thread = store.create_thread(&agent.id).unwrap();
    let files = store.attachments_dir();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));
    let (_, staged) = upload(&app, PNG.to_vec(), "image/png").await;
    let staged = staged["id"].as_str().unwrap().to_string();
    let (_, sent) = upload(&app, PNG.to_vec(), "image/png").await;
    let sent = sent["id"].as_str().unwrap().to_string();
    open_store(&dir)
        .append_user_turn_message_for_agent_with_attachments(
            &agent.id,
            &thread.id,
            "sent",
            std::slice::from_ref(&sent),
        )
        .unwrap();

    let (status, _) = delete(&app, &format!("/api/attachments/{staged}")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!files.join(&staged).exists(), "file gone");
    assert_eq!(
        get(&app, &format!("/api/attachments/{staged}"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    let (status, body) = delete(&app, &format!("/api/attachments/{sent}")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_api_error(&body, "attachment_in_use");
    assert!(files.join(&sent).exists(), "a sent image stays");

    for missing in ["att_01ARZ3NDEKTSV4RRFFQ69G5FAV", "..%2F..%2Fstore.sqlite"] {
        let (status, body) = delete(&app, &format!("/api/attachments/{missing}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}: {body}");
    }
    assert!(dir.join("store.sqlite").exists());
}

#[test]
fn deleting_a_thread_or_an_agent_deletes_the_image_files_too() {
    let dir = temp_dir("delete-files");
    let store = open_store(&dir);
    let files = store.attachments_dir();
    std::fs::create_dir_all(&files).unwrap();
    let staged = |id: &str| {
        std::fs::write(files.join(id), PNG.as_slice()).unwrap();
        store.insert_attachment(id, "image/png", 4).unwrap();
        id.to_string()
    };

    let ada = store.create_agent("Ada").unwrap();
    let bob = store.create_agent("Bob").unwrap();
    let kept = store.create_thread(&ada.id).unwrap();
    let dropped = store.create_thread(&bob.id).unwrap();
    let in_kept = staged("att_KEPT000000000000000000000");
    let in_dropped = staged("att_DROPPED00000000000000000");
    for (agent, thread, id) in [(&ada, &kept, &in_kept), (&bob, &dropped, &in_dropped)] {
        store
            .append_user_turn_message_for_agent_with_attachments(
                &agent.id,
                &thread.id,
                "look",
                std::slice::from_ref(id),
            )
            .unwrap();
    }
    store.delete_thread(&dropped.id).unwrap();
    assert!(!files.join(&in_dropped).exists(), "thread's image deleted");
    assert!(files.join(&in_kept).exists(), "other thread untouched");

    store.delete_agent(&ada.id).unwrap();
    assert!(!files.join(&in_kept).exists(), "agent's DM images deleted");
}

#[tokio::test(start_paused = true)]
async fn the_running_server_purges_old_orphans_periodically() {
    let dir = temp_dir("periodic-purge");
    let store = open_store(&dir);
    let files = store.attachments_dir();
    std::fs::create_dir_all(&files).unwrap();
    let id = "att_OLDORPHAN0000000000000001";
    std::fs::write(files.join(id), PNG.as_slice()).unwrap();
    rusqlite::Connection::open(store.path())
        .unwrap()
        .execute(
            "INSERT INTO message_attachments (id, message_id, mime, bytes, position, created_at) \
             VALUES (?1, NULL, 'image/png', 4, NULL, '1000.000000000Z')",
            [id],
        )
        .unwrap();
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let purger = krewos_runtime::attachments::spawn_orphan_attachment_purger(
        state,
        std::time::Duration::from_secs(3600),
    );
    tokio::task::yield_now().await;
    tokio::time::sleep(std::time::Duration::from_secs(3601)).await;
    for _ in 0..500 {
        if !files.join(id).exists() {
            break;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    purger.abort();
    assert!(
        !files.join(id).exists(),
        "the hourly sweep removed the orphan"
    );
}

#[tokio::test]
async fn get_is_404_for_unknown_ids_lost_files_and_paths() {
    let dir = temp_dir("get-404");
    let store = open_store(&dir);
    let files = store.attachments_dir();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));
    let (_, uploaded) = upload(&app, PNG.to_vec(), "image/png").await;
    let lost = uploaded["id"].as_str().unwrap().to_string();
    std::fs::remove_file(files.join(&lost)).unwrap();
    for uri in [
        "/api/attachments/att_01ARZ3NDEKTSV4RRFFQ69G5FAV".to_string(),
        format!("/api/attachments/{lost}"),
        "/api/attachments/..%2Fstore.sqlite".to_string(),
        "/api/attachments/att_..%2F..%2Fstore.sqlite".to_string(),
    ] {
        let response = get(&app, &uri).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn one_byte_over_the_route_limit_is_still_image_too_large() {
    use krewos_runtime::attachments::ATTACHMENT_ROUTE_BODY_LIMIT_BYTES;
    let dir = temp_dir("route-limit");
    let app = app(&dir);
    let (status, json) = upload(
        &app,
        padded(PNG.as_slice(), ATTACHMENT_ROUTE_BODY_LIMIT_BYTES + 1),
        "image/png",
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_api_error(&json, "image_too_large");
}

#[test]
fn purge_removes_old_interrupted_upload_temp_files() {
    let dir = temp_dir("purge-tmp");
    let store = open_store(&dir);
    let files = store.attachments_dir();
    std::fs::create_dir_all(&files).unwrap();
    let tmp = files.join(".tmp-att_01ARZ3NDEKTSV4RRFFQ69G5FAV");
    std::fs::write(&tmp, PNG.as_slice()).unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 86_400);
    std::fs::File::options()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let report = store
        .purge_orphan_attachments(ORPHAN_ATTACHMENT_MAX_AGE_SECS)
        .unwrap();
    assert_eq!(report.stray_files, 1);
    assert!(!tmp.exists());
}

#[tokio::test]
async fn large_photos_are_stored_resized_and_the_reply_reports_the_stored_size() {
    let dir = temp_dir("resize");
    let app = app(&dir);
    let photo = images::jpeg(4000, 3000);
    let (status, json) = upload(&app, photo.clone(), "image/jpeg").await;
    assert_eq!(status, StatusCode::CREATED, "{json}");
    assert_eq!(json["mime"], "image/jpeg");
    let stored = std::fs::read(dir.join("attachments").join(json["id"].as_str().unwrap())).unwrap();
    assert_eq!(json["bytes"], stored.len(), "reply bytes match the file");
    assert!(stored.len() < photo.len());
    assert_eq!(images::dimensions(&stored), (1568, 1176));
}

#[tokio::test]
async fn undecodable_images_are_422_and_leave_no_file_and_no_row() {
    let dir = temp_dir("422");
    let store = open_store(&dir);
    let db = store.path().to_path_buf();
    let app = store_api_test_router(RuntimeApiState::with_sqlite_store(
        RuntimeEventBus::new(),
        store,
    ));
    let png = images::png(64, 64);
    let truncated = png[..png.len() / 2].to_vec();
    let (status, json) = upload(&app, truncated, "image/png").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{json}");
    assert_api_error(&json, "unreadable_image");
    let files: Vec<_> = std::fs::read_dir(dir.join("attachments"))
        .map(|entries| entries.flatten().collect())
        .unwrap_or_default();
    assert!(files.is_empty(), "no file, no temp file: {files:?}");
    let rows: i64 = rusqlite::Connection::open(db)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM message_attachments", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}
