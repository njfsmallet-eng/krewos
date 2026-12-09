//! Integration tests for `/api/agents/{agent_id}/workspace/*` (Workspace File Explorer).

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::shell_exec::{SandboxGid, SandboxIdentity, SandboxUid};
use krewos_runtime::store::SqliteStore;
use krewos_runtime::workspace::{
    WORKSPACE_UPLOAD_MAX_BYTES, WorkspaceSandboxOp, WorkspaceSandboxSpec,
};
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, store_api_test_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const VALID_1X1_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn test_app(workspace_root: &std::path::Path) -> axum::Router {
    let store = SqliteStore::open(":memory:").expect("in-memory sqlite");
    store.migrate().expect("migrate");
    store.create_agent("Helios").expect("create helios");
    store.create_agent("Morgan").expect("create morgan");
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
        .with_workspace_root(workspace_root.to_path_buf());
    store_api_test_router(state)
}

async fn request_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(val) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(val.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body bytes")
        .to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

async fn upload_bytes(app: &axum::Router, uri: &str, bytes: &[u8]) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(bytes.to_vec()))
        .expect("upload request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let out = response
        .into_body()
        .collect()
        .await
        .expect("body bytes")
        .to_bytes();
    let json = serde_json::from_slice(&out)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&out) }));
    (status, json)
}

#[tokio::test]
async fn listing_empty_agent_workspace_lazily_creates_agent_dir_and_returns_empty_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    let (status, body) =
        request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["agent_id"], "helios");
    assert_eq!(body["path"], "");
    assert_eq!(body["parent_path"], Value::Null);
    assert_eq!(body["entries"], json!([]));
    assert!(temp.path().join("helios").is_dir());
}

#[tokio::test]
async fn mkdir_upload_list_preview_download_and_delete_round_trip() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    // 1. Create nested directories
    let (status, mkdir1) = request_json(
        &app,
        Method::POST,
        "/api/agents/helios/workspace/mkdir",
        Some(json!({ "path": "reports" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mkdir1}");
    assert_eq!(mkdir1["path"], "reports");

    let (status, mkdir2) = request_json(
        &app,
        Method::POST,
        "/api/agents/helios/workspace/mkdir",
        Some(json!({ "path": "reports/2026" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{mkdir2}");
    assert_eq!(mkdir2["path"], "reports/2026");

    // Hidden directory for skills
    for dir in [".agents", ".agents/skills", ".agents/skills/audit"] {
        let (st, _) = request_json(
            &app,
            Method::POST,
            "/api/agents/helios/workspace/mkdir",
            Some(json!({ "path": dir })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 2. Upload Markdown, hidden skill file, PNG image, and binary file
    let md_text = "# Mission Report\n\nAll systems nominal.\n";
    let (status, up_md) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fsummary.md",
        md_text.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{up_md}");
    assert_eq!(up_md["name"], "summary.md");
    assert_eq!(up_md["path"], "reports/2026/summary.md");
    assert_eq!(up_md["size"], md_text.len());
    assert_eq!(up_md["overwritten"], false);

    let (status, up_skill) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=.agents%2Fskills%2Faudit%2FSKILL.md",
        b"---\nname: audit\ndescription: Audit helper\n---\nRun checks.\n",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{up_skill}");

    let (status, up_png) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fchart.png",
        VALID_1X1_PNG,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{up_png}");

    let binary_payload = &[0x00, 0xFF, 0x80, 0x7F, 0x01, 0x02];
    let (status, up_bin) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Farchive.bin",
        binary_payload,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{up_bin}");

    // Root file to verify dir-before-file sorting
    let (status, _) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=notes.txt",
        b"root note",
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3. List root: normal directories (`reports`), then hidden directories (`.agents`), then files (`notes.txt`)
    let (status, root_list) =
        request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(status, StatusCode::OK, "{root_list}");
    let entries = root_list["entries"].as_array().expect("entries array");
    let summary: Vec<(&str, &str, bool)> = entries
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap(),
                e["kind"].as_str().unwrap(),
                e["hidden"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("reports", "dir", false),
            (".agents", "dir", true),
            ("notes.txt", "file", false),
        ]
    );

    // 4. List `reports/2026`
    let (status, sub_list) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace?path=reports%2F2026",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sub_list}");
    assert_eq!(sub_list["path"], "reports/2026");
    assert_eq!(sub_list["parent_path"], "reports");
    let sub_names: Vec<&str> = sub_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(sub_names, vec!["archive.bin", "chart.png", "summary.md"]);

    // 5. Preview Markdown file
    let (status, md_preview) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fsummary.md",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{md_preview}");
    assert_eq!(md_preview["preview_kind"], "markdown");
    assert_eq!(md_preview["content"], md_text);
    assert_eq!(md_preview["truncated"], false);
    assert_eq!(
        md_preview["download_path"],
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fsummary.md&download=1"
    );

    // 5b. Verify `/ui/workspace` SSR HTML fragment renders entries, hidden toggle, and Markdown preview
    let full_state = {
        let store = SqliteStore::open(":memory:").expect("in-memory sqlite");
        store.migrate().expect("migrate");
        store.create_agent("Helios").expect("create helios");
        store.create_agent("Morgan").expect("create morgan");
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
            .with_workspace_root(temp.path().to_path_buf())
    };
    let full_app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        full_state,
    );
    let ui_root_resp = full_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ui/workspace?agent=helios")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_root_resp.status(), StatusCode::OK);
    let html_root = String::from_utf8(
        ui_root_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(html_root.contains("data-workspace-dir=\"reports\""));
    assert!(html_root.contains("data-workspace-dir=\".agents\""));

    let ui_preview_resp = full_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ui/workspace?agent=helios&dir=reports%2F2026&file=reports%2F2026%2Fsummary.md")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let html_preview = String::from_utf8(
        ui_preview_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html_preview.contains("<h1>Mission Report</h1>"),
        "{html_preview}"
    );

    let ui_browser_resp = full_app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ui/browser?agent=morgan&notice=Sidecar%20offline")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_browser_resp.status(), StatusCode::OK);
    let html_browser = String::from_utf8(
        ui_browser_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(
        html_browser.contains("data-browser-console")
            && html_browser.contains("data-browser-agent=\"morgan\"")
            && html_browser.contains("data-browser-connected=\"false\"")
            && html_browser.contains("Sidecar offline"),
        "{html_browser}"
    );

    // 6. Preview PNG image + fetch inline=1
    let (status, img_preview) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fchart.png",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{img_preview}");
    assert_eq!(img_preview["preview_kind"], "image");
    assert_eq!(
        img_preview["inline_path"],
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fchart.png&inline=1"
    );

    let inline_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/agents/helios/workspace/file?path=reports%2F2026%2Fchart.png&inline=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(inline_resp.status(), StatusCode::OK);
    assert_eq!(
        inline_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    assert_eq!(
        inline_resp
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );

    // 7. Download file with download=1
    let dl_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(
                    "/api/agents/helios/workspace/file?path=reports%2F2026%2Fsummary.md&download=1",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    assert_eq!(
        dl_resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap(),
        "attachment; filename=\"summary.md\""
    );
    let dl_bytes = dl_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&dl_bytes[..], md_text.as_bytes());

    // 8. Preview binary file
    let (status, bin_preview) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Farchive.bin",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bin_preview}");
    assert_eq!(bin_preview["preview_kind"], "binary");
    assert_eq!(bin_preview["content"], Value::Null);

    // 9. Overwrite existing file on upload
    let updated_md = "# Updated Report\n";
    let (status, up_over) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=reports%2F2026%2Fsummary.md",
        updated_md.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{up_over}");
    assert_eq!(up_over["overwritten"], true);
    assert_eq!(up_over["size"], updated_md.len());

    // 10. Delete single file
    let (status, del_file) = request_json(
        &app,
        Method::DELETE,
        "/api/agents/helios/workspace/entry?path=reports%2F2026%2Farchive.bin",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{del_file}");
    assert_eq!(del_file["deleted"], true);

    // 11. Delete non-empty directory recursively
    let (status, del_dir) = request_json(
        &app,
        Method::DELETE,
        "/api/agents/helios/workspace/entry?path=reports",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{del_dir}");
    assert!(!temp.path().join("helios").join("reports").exists());
}

#[tokio::test]
async fn workspace_sort_recent_orders_dirs_and_files_newest_first_with_recursive_dir_mtime() {
    use std::fs::{FileTimes, OpenOptions};
    use std::time::{Duration, UNIX_EPOCH};

    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    // Create directories and files
    for dir in ["alpha_dir", "zeta_dir", "zeta_dir/nested"] {
        let (st, _) = request_json(
            &app,
            Method::POST,
            "/api/agents/helios/workspace/mkdir",
            Some(json!({ "path": dir })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    for (path, content) in [
        ("alpha_dir/old.txt", b"old dir file" as &[u8]),
        ("zeta_dir/nested/fresh.txt", b"fresh nested file"),
        ("alpha.txt", b"older root file"),
        ("zeta.txt", b"newer root file"),
    ] {
        let encoded = krewos_web::bootstrap::query_escape(path);
        let (st, _) = upload_bytes(
            &app,
            &format!("/api/agents/helios/workspace/file?path={encoded}"),
            content,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let helios_root = temp.path().join("helios");
    let set_file_mtime = |rel: &str, secs: u64| {
        let p = helios_root.join(rel);
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        let times = FileTimes::new().set_modified(t);
        let f = OpenOptions::new().write(true).open(&p).expect("open file");
        f.set_times(times).expect("set file times");
    };

    // alpha_dir has an older file (2_000_000_100), while zeta_dir/nested/fresh.txt is newer (2_000_000_900).
    // Recursive mtime must bubble zeta_dir above alpha_dir.
    set_file_mtime("alpha_dir/old.txt", 2_000_000_100);
    set_file_mtime("zeta_dir/nested/fresh.txt", 2_000_000_900);

    // Root files: alpha.txt is older (2_000_000_200), zeta.txt is newer (2_000_000_800).
    set_file_mtime("alpha.txt", 2_000_000_200);
    set_file_mtime("zeta.txt", 2_000_000_800);

    // 1. Default sort (alpha): directories A->Z, then files A->Z
    let (st, alpha_list) =
        request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(st, StatusCode::OK);
    let alpha_names: Vec<&str> = alpha_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        alpha_names,
        vec!["alpha_dir", "zeta_dir", "alpha.txt", "zeta.txt"]
    );

    // 2. Recent sort (sort=recent): directories newest->oldest (recursive mtime), then files newest->oldest
    let (st, recent_list) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace?sort=recent",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let recent_entries = recent_list["entries"].as_array().unwrap();
    let recent_names: Vec<&str> = recent_entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        recent_names,
        vec!["zeta_dir", "alpha_dir", "zeta.txt", "alpha.txt"]
    );
    assert_eq!(
        recent_entries[0]["modified_at"].as_str(),
        Some("2000000900"),
        "zeta_dir modified_at must reflect its newest nested descendant"
    );

    // 3. Verify `/ui/workspace?agent=helios&sort=recent` SSR order and sort button state
    let full_state = {
        let store = SqliteStore::open(":memory:").expect("in-memory sqlite");
        store.migrate().expect("migrate");
        store.create_agent("Helios").expect("create helios");
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
            .with_workspace_root(temp.path().to_path_buf())
    };
    let full_app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        full_state,
    );
    let ui_recent_resp = full_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ui/workspace?agent=helios&sort=recent")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_recent_resp.status(), StatusCode::OK);
    let html_recent = String::from_utf8(
        ui_recent_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(html_recent.contains("data-workspace-sort=\"recent\""));
    assert!(html_recent.contains("data-inscription=\"Sort: Recent\""));
    let pos_zeta_dir = html_recent
        .find("data-workspace-dir=\"zeta_dir\"")
        .expect("zeta_dir in html");
    let pos_alpha_dir = html_recent
        .find("data-workspace-dir=\"alpha_dir\"")
        .expect("alpha_dir in html");
    let pos_zeta_file = html_recent
        .find("data-workspace-file=\"zeta.txt\"")
        .expect("zeta.txt in html");
    let pos_alpha_file = html_recent
        .find("data-workspace-file=\"alpha.txt\"")
        .expect("alpha.txt in html");
    assert!(
        pos_zeta_dir < pos_alpha_dir
            && pos_alpha_dir < pos_zeta_file
            && pos_zeta_file < pos_alpha_file,
        "SSR HTML must order newest dirs first then newest files first: {html_recent}"
    );
}

#[tokio::test]
async fn workspace_alpha_sort_avoids_recursive_dir_walk_and_recent_sort_skips_noisy_cache_dirs() {
    use std::fs::{FileTimes, OpenOptions};
    use std::time::{Duration, UNIX_EPOCH};

    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    for dir in [
        "app_dir",
        "app_dir/src",
        "repo_dir",
        "repo_dir/.git",
        "repo_dir/.git/objects",
    ] {
        let (st, _) = request_json(
            &app,
            Method::POST,
            "/api/agents/helios/workspace/mkdir",
            Some(json!({ "path": dir })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    for (path, content) in [
        ("app_dir/src/main.rs", b"fn main() {}" as &[u8]),
        ("repo_dir/README.md", b"# Repo"),
        ("repo_dir/.git/objects/pack.idx", b"pack"),
    ] {
        let encoded = krewos_web::bootstrap::query_escape(path);
        let (st, _) = upload_bytes(
            &app,
            &format!("/api/agents/helios/workspace/file?path={encoded}"),
            content,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let helios_root = temp.path().join("helios");
    let set_file_mtime = |rel: &str, secs: u64| {
        let p = helios_root.join(rel);
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        let times = FileTimes::new().set_modified(t);
        let f = OpenOptions::new().write(true).open(&p).expect("open file");
        f.set_times(times).expect("set file times");
    };

    // app_dir has a newer source file (2_000_000_900), while repo_dir only has an even newer
    // `.git/objects/pack.idx` (2_000_000_999) and an older README.md (2_000_000_200).
    set_file_mtime("app_dir/src/main.rs", 2_000_000_900);
    set_file_mtime("repo_dir/README.md", 2_000_000_200);
    set_file_mtime("repo_dir/.git/objects/pack.idx", 2_000_000_999);

    // 1. Default alpha sort must NOT recursively walk subdirectories to overwrite dir mtime.
    let (st, alpha_list) =
        request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(st, StatusCode::OK);
    let alpha_entries = alpha_list["entries"].as_array().unwrap();
    let alpha_app = alpha_entries
        .iter()
        .find(|e| e["name"] == "app_dir")
        .expect("app_dir entry");
    assert_ne!(
        alpha_app["modified_at"].as_str(),
        Some("2000000900"),
        "alpha sort must use direct directory mtime instead of walking nested descendants"
    );

    // 2. Recent sort must bubble `app_dir/src/main.rs` (2_000_000_900) above `repo_dir`
    // while ignoring noisy `.git/` object timestamps (2_000_000_999).
    let (st, recent_list) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace?sort=recent",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let recent_entries = recent_list["entries"].as_array().unwrap();
    let recent_names: Vec<&str> = recent_entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(recent_names, vec!["app_dir", "repo_dir"]);
    assert_eq!(
        recent_entries[0]["modified_at"].as_str(),
        Some("2000000900"),
        "app_dir must bubble its nested source file mtime under sort=recent"
    );
    assert_ne!(
        recent_entries[1]["modified_at"].as_str(),
        Some("2000000999"),
        "repo_dir must skip noisy .git internals under sort=recent"
    );
}

#[tokio::test]
async fn rejects_unknown_agent_path_traversal_root_deletion_and_conflicts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    // Unknown agent
    let (status, _) = request_json(&app, Method::GET, "/api/agents/unknown/workspace", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Path traversal attempts
    for bad in [
        "..",
        "../morgan",
        "reports/../../morgan",
        "a//b",
        "a/./b",
        "a\\b",
    ] {
        let encoded = krewos_web::bootstrap::query_escape(bad);
        let uri = format!("/api/agents/helios/workspace?path={encoded}");
        let (status, body) = request_json(&app, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path={bad:?} body={body}");
        assert_eq!(body["error"], "invalid_workspace_path");
    }

    // Cannot delete workspace root
    let (status, body) = request_json(
        &app,
        Method::DELETE,
        "/api/agents/helios/workspace/entry?path=",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Deleting non-existent entry returns 404
    let (status, _) = request_json(
        &app,
        Method::DELETE,
        "/api/agents/helios/workspace/entry?path=ghost.txt",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Duplicate mkdir returns 409 Conflict
    let (status, _) = request_json(
        &app,
        Method::POST,
        "/api/agents/helios/workspace/mkdir",
        Some(json!({ "path": "docs" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, dup) = request_json(
        &app,
        Method::POST,
        "/api/agents/helios/workspace/mkdir",
        Some(json!({ "path": "docs" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{dup}");
    assert_eq!(dup["error"], "already_exists");

    // Uploading a file where a directory exists returns 409 Conflict
    let (status, dir_conflict) =
        upload_bytes(&app, "/api/agents/helios/workspace/file?path=docs", b"hi").await;
    assert_eq!(status, StatusCode::CONFLICT, "{dir_conflict}");
    assert_eq!(dir_conflict["error"], "is_a_directory");

    // Oversize upload (> WORKSPACE_UPLOAD_MAX_BYTES) returns 413 Payload Too Large
    let oversize = vec![b'a'; WORKSPACE_UPLOAD_MAX_BYTES + 1];
    let (status, too_large) = upload_bytes(
        &app,
        "/api/agents/helios/workspace/file?path=huge.bin",
        &oversize,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{too_large}");
    assert_eq!(too_large["error"], "file_too_large");
}

#[test]
fn switch_to_sandbox_identity_builds_scrubbed_commands_without_interpolating_paths() {
    let uid = SandboxUid::new(10001).unwrap();
    let gid = SandboxGid::new(10001).unwrap();
    let identity = SandboxIdentity::SwitchTo { uid, gid };
    let root = std::path::Path::new("/workspace/helios");
    let target = std::path::Path::new("/workspace/helios/tricky $(uname) dir");

    let spec = WorkspaceSandboxSpec::build(
        identity,
        WorkspaceSandboxOp::Mkdir {
            agent_root: root,
            parent_dir: root,
            target_dir: target,
        },
    );
    assert_eq!(spec.program, "/bin/bash");
    assert_eq!(spec.identity, identity);
    // Script sits at args[1]; user path is passed as positional argument, never spliced into args[1].
    let script = &spec.args[1];
    assert!(
        !script.contains("tricky"),
        "target path must never be interpolated into script: {script}"
    );
    assert!(
        spec.args
            .iter()
            .any(|arg| arg.contains("tricky $(uname) dir"))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_symlink_traversal_and_only_deletes_link_not_target() {
    let temp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let secret_file = outside.path().join("secret.txt");
    std::fs::write(&secret_file, b"top secret").expect("write secret");

    let app = test_app(temp.path());
    // Lazily create helios dir
    let (st, _) = request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(st, StatusCode::OK);

    let link_dir = temp.path().join("helios").join("escape_dir");
    std::os::unix::fs::symlink(outside.path(), &link_dir).expect("symlink dir");
    let link_file = temp.path().join("helios").join("escape_file.txt");
    std::os::unix::fs::symlink(&secret_file, &link_file).expect("symlink file");

    // Listing through a symlinked directory is refused
    let (st, body) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace?path=escape_dir",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Reading a symlinked file is refused
    let (st, body) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace/file?path=escape_file.txt",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    // Deleting the symlink removes the link itself, leaving the outside target intact
    let (st, _) = request_json(
        &app,
        Method::DELETE,
        "/api/agents/helios/workspace/entry?path=escape_dir",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(secret_file.exists(), "outside target must remain intact");
}

#[tokio::test]
async fn ui_workspace_file_preview_redacts_agent_vault_secrets() {
    use krewos_runtime::vault::{VaultKey, VaultScope};

    let temp = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::open(":memory:").expect("in-memory sqlite");
    store.migrate().expect("migrate");
    let helios = store.create_agent("Helios").expect("create helios");

    let secret_value = "sk-live-super-secret-vault-value-987654";
    let scope = VaultScope::Agent(helios.id.clone());
    let ciphertext = VaultKey::from_env()
        .encrypt(&scope, "API_SECRET_TOKEN", secret_value)
        .expect("encrypt secret");
    store
        .save_vault_secret(
            None,
            &scope,
            "API_SECRET_TOKEN",
            "API Secret Token",
            None,
            None,
            &ciphertext,
            None,
        )
        .expect("save secret");

    let helios_dir = temp.path().join(&helios.id);
    std::fs::create_dir_all(&helios_dir).expect("create helios workspace dir");
    std::fs::write(
        helios_dir.join("config.txt"),
        format!("token = {secret_value}\n"),
    )
    .expect("write config.txt");

    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
        .with_workspace_root(temp.path().to_path_buf());
    let full_app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state,
    );

    let resp = full_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(format!("/ui/workspace?agent={}&file=config.txt", helios.id))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        resp.into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec(),
    )
    .expect("utf8 html");
    assert!(
        !html.contains(secret_value),
        "SSR workspace preview must redact Vault secret values, got: {html}"
    );
    assert!(
        html.contains("[REDACTED:API_SECRET_TOKEN]"),
        "SSR workspace preview must show redaction marker, got: {html}"
    );
}

#[tokio::test]
async fn workspace_lists_four_groups_in_alpha_and_recent_sort() {
    use std::fs::{FileTimes, OpenOptions};
    use std::time::{Duration, UNIX_EPOCH};

    let temp = tempfile::tempdir().expect("tempdir");
    let app = test_app(temp.path());

    for dir in ["alpha_dir", "zeta_dir", ".a_dir", ".z_dir"] {
        let (st, _) = request_json(
            &app,
            Method::POST,
            "/api/agents/helios/workspace/mkdir",
            Some(json!({ "path": dir })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    for (path, content) in [
        ("alpha_dir/old.txt", b"old dir file" as &[u8]),
        ("zeta_dir/fresh.txt", b"fresh dir file"),
        (".a_dir/old.txt", b"old hidden dir file"),
        (".z_dir/fresh.txt", b"newest hidden dir file"),
        ("alpha.txt", b"older root file"),
        ("zeta.txt", b"newer root file"),
        (".a_file", b"older hidden file"),
        (".z_file", b"newest hidden file"),
    ] {
        let encoded = krewos_web::bootstrap::query_escape(path);
        let (st, _) = upload_bytes(
            &app,
            &format!("/api/agents/helios/workspace/file?path={encoded}"),
            content,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let helios_root = temp.path().join("helios");
    let set_file_mtime = |rel: &str, secs: u64| {
        let p = helios_root.join(rel);
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        let times = FileTimes::new().set_modified(t);
        let f = OpenOptions::new().write(true).open(&p).expect("open file");
        f.set_times(times).expect("set file times");
    };

    set_file_mtime("alpha_dir/old.txt", 2_000_000_100);
    set_file_mtime("zeta_dir/fresh.txt", 2_000_000_900);
    set_file_mtime(".a_dir/old.txt", 2_000_000_150);
    set_file_mtime(".z_dir/fresh.txt", 2_000_000_990);
    set_file_mtime("alpha.txt", 2_000_000_200);
    set_file_mtime("zeta.txt", 2_000_000_800);
    set_file_mtime(".a_file", 2_000_000_250);
    set_file_mtime(".z_file", 2_000_000_999);

    let (st, alpha_list) =
        request_json(&app, Method::GET, "/api/agents/helios/workspace", None).await;
    assert_eq!(st, StatusCode::OK);
    let alpha_names: Vec<&str> = alpha_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        alpha_names,
        vec![
            "alpha_dir",
            "zeta_dir",
            ".a_dir",
            ".z_dir",
            "alpha.txt",
            "zeta.txt",
            ".a_file",
            ".z_file",
        ]
    );

    let (st, recent_list) = request_json(
        &app,
        Method::GET,
        "/api/agents/helios/workspace?sort=recent",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let recent_names: Vec<&str> = recent_list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        recent_names,
        vec![
            "zeta_dir",
            "alpha_dir",
            ".z_dir",
            ".a_dir",
            "zeta.txt",
            "alpha.txt",
            ".z_file",
            ".a_file",
        ]
    );

    let full_state = {
        let store = SqliteStore::open(":memory:").expect("in-memory sqlite");
        store.migrate().expect("migrate");
        store.create_agent("Helios").expect("create helios");
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
            .with_workspace_root(temp.path().to_path_buf())
    };
    let full_app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        full_state,
    );
    let ui_resp = full_app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/ui/workspace?agent=helios&sort=recent")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ui_resp.status(), StatusCode::OK);
    let html = String::from_utf8(
        ui_resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();

    let pos_dirs = html
        .find("data-workspace-section=\"dirs\"")
        .expect("dirs section");
    let pos_hidden_dirs = html
        .find("data-workspace-section=\"hidden-dirs\"")
        .expect("hidden-dirs section");
    let pos_files = html
        .find("data-workspace-section=\"files\"")
        .expect("files section");
    let pos_hidden_files = html
        .find("data-workspace-section=\"hidden-files\"")
        .expect("hidden-files section");
    assert!(
        pos_dirs < pos_hidden_dirs && pos_hidden_dirs < pos_files && pos_files < pos_hidden_files,
        "SSR HTML must order the 4 section headers cleanly: {html}"
    );
    assert_eq!(
        html.matches("class=\"workspace__section-count\">2<")
            .count(),
        4,
        "each of the 4 groups must display count 2: {html}"
    );
}
