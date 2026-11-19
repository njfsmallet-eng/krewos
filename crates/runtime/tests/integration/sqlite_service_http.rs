//! Hermetic HTTP boundaries: a slow SQLite worker must not occupy the async request thread.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router, store::SqliteStore};
use tower::ServiceExt;

fn fixture() -> (tempfile::TempDir, RuntimeApiState, axum::Router) {
    let dir = tempfile::tempdir().expect("fixture");
    let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
    store.migrate().expect("migrate");
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let app = app_router(leptos::config::LeptosOptions::default(), state.clone());
    (dir, state, app)
}

#[tokio::test(flavor = "current_thread")]
async fn http_and_ssr_wait_for_sqlite_without_blocking_liveness() {
    let (_dir, state, app) = fixture();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocked = state
        .sqlite_service()
        .expect("service")
        .submit(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            Ok(())
        })
        .expect("blocked job");
    started_rx.await.expect("started");
    let api = app.clone();
    let api_task = tokio::spawn(async move {
        api.oneshot(
            Request::builder()
                .uri("/api/agents")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
    });
    let page = app.clone();
    let page_task = tokio::spawn(async move {
        page.oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response")
    });
    tokio::task::yield_now().await;
    let health = app
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("health");
    assert_eq!(health.status(), StatusCode::OK);
    assert!(!api_task.is_finished(), "API is waiting on SQLite");
    assert!(!page_task.is_finished(), "SSR is waiting on SQLite");
    release_tx.send(()).expect("release");
    blocked.await.expect("worker result");
    assert_eq!(api_task.await.expect("join").status(), StatusCode::OK);
    assert_eq!(page_task.await.expect("join").status(), StatusCode::OK);
}

#[tokio::test(flavor = "current_thread")]
async fn saturation_is_a_retryable_503_and_does_not_apply_rejected_mutations() {
    let (_dir, state, app) = fixture();
    let service = state.sqlite_service().expect("service");
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocked = service
        .submit(move |_| {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            Ok(())
        })
        .expect("blocked");
    started_rx.await.expect("started");
    let waiting: Vec<_> = (0..128)
        .map(|_| service.submit(|_| Ok(())).expect("queued"))
        .collect();
    for (method, path, body) in [
        ("GET", "/api/agents", Body::empty()),
        ("POST", "/api/agents", Body::from(r#"{"name":"Rejected"}"#)),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(body)
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()["retry-after"], "1");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("JSON");
        assert_eq!(json["error"], "store_busy");
    }
    let fragment = app
        .oneshot(
            Request::builder()
                .uri("/ui/cosmos")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("fragment");
    assert_eq!(fragment.status(), StatusCode::SERVICE_UNAVAILABLE);
    release_tx.send(()).expect("release");
    blocked.await.expect("blocked job");
    for reply in waiting {
        reply.await.expect("queued job");
    }
    assert!(
        service
            .submit(|store| store.list_agents())
            .expect("audit")
            .await
            .expect("agents")
            .is_empty()
    );
}
