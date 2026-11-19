//! Integration tests for background worker supervision, bounded graceful shutdown,
//! and liveness/readiness/capability reporting (`GET /api/health*`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use futures::StreamExt;
use http_body_util::BodyExt;
use krewos_runtime::auth::{AuthConfig, AuthService, secure_router};
use krewos_runtime::clock::SystemClock;
use krewos_runtime::dream_jobs::{DreamJobRow, DreamJobStatus};
use krewos_runtime::ids::AgentId;
use krewos_runtime::mcp_config::{McpServerEndpoint, ResolvedMcpServer};
use krewos_runtime::mcp_transport::{McpClientSettings, McpConnectTimeout, McpServerHealthStatus};
use krewos_runtime::shell_exec::{SandboxIdentity, ShellExecConfig};
use krewos_runtime::store::{
    AcceptDmTurnInput, AcceptGroupTurnInput, SqliteStore, StoreError, TurnStatus,
};
use krewos_runtime::test_seams::{dream_test_inject_pass_panics, group_turn_test_inject_panics};
use krewos_runtime::{
    ByokCredentials, MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES, OpenAiCompatConfig,
    ReadinessReport, ReadinessStatus, RuntimeApiState, RuntimeEventBus, SupervisedWorkerKind,
    WorkerHealthState, spawn_dream_worker, store_api_test_router,
};
use tower::ServiceExt;

fn temp_store() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::open(dir.path().join("krewos.sqlite")).expect("open sqlite");
    store.migrate().expect("migrate sqlite");
    (dir, store)
}

async fn response_json<T: serde::de::DeserializeOwned>(response: axum::response::Response) -> T {
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    serde_json::from_slice(&bytes).expect("deserialize json")
}

/// Spawn a local mock OpenAI-compatible `/v1/chat/completions` endpoint that sleeps for `delay`
/// before replying with `reply`.
async fn spawn_delayed_llm_server(delay: Duration, reply: &'static str) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            tokio::time::sleep(delay).await;
            Json(serde_json::json!({
                "id": "chatcmpl-test",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": reply
                    },
                    "finish_reason": "stop"
                }]
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock llm");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn health_live_and_ready_report_healthy_and_shutting_down_states() {
    let (_dir, store) = temp_store();
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::with_server_byok(bus, ByokCredentials::new("llm", "sk-test-key"))
        .with_openai_compat_config(OpenAiCompatConfig::new(
            "https://llm.example.test/v1",
            "gpt-test-main",
        ))
        .with_dream_openai_compat_config(OpenAiCompatConfig::new(
            "https://llm.example.test/v1",
            "gpt-test-dream",
        ))
        .with_attached_sqlite_store(store);
    let router = store_api_test_router(state.clone());

    for path in ["/api/health", "/api/health/live"] {
        let resp = router
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .expect("health response");
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"ok");
    }

    let ready_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("ready response");
    assert_eq!(ready_resp.status(), StatusCode::OK);
    let report: ReadinessReport = response_json(ready_resp).await;
    assert!(report.ready);
    assert!(!report.shutting_down);
    assert_eq!(report.status, ReadinessStatus::Ready);
    assert_eq!(report.workers.sqlite.state, WorkerHealthState::Running);
    assert!(report.capabilities.llm.configured);
    assert_eq!(
        report.capabilities.llm.model.as_deref(),
        Some("gpt-test-main")
    );
    assert_eq!(
        report.capabilities.llm.dream_model.as_deref(),
        Some("gpt-test-dream")
    );
    assert!(!report.capabilities.shell_exec.enabled);

    // Initiate shutdown: both liveness and readiness transition to 503.
    state.begin_shutdown();

    let live_after = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health/live")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("live response after shutdown");
    assert_eq!(live_after.status(), StatusCode::SERVICE_UNAVAILABLE);

    let ready_after = router
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("ready response after shutdown");
    assert_eq!(ready_after.status(), StatusCode::SERVICE_UNAVAILABLE);
    let report_after: ReadinessReport = response_json(ready_after).await;
    assert!(!report_after.ready);
    assert!(report_after.shutting_down);
    assert_eq!(report_after.status, ReadinessStatus::NotReady);
    assert_eq!(report_after.reason.as_deref(), Some("shutting_down"));
}

#[tokio::test]
async fn ready_reports_not_ready_without_sqlite_store_and_allows_missing_byok_when_store_attached()
{
    let bus = RuntimeEventBus::new();
    let storeless_state = RuntimeApiState::new(bus.clone());
    let storeless_router = store_api_test_router(storeless_state);

    let resp = storeless_router
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("ready without store");
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let report: ReadinessReport = response_json(resp).await;
    assert!(!report.ready);
    assert_eq!(report.status, ReadinessStatus::NotReady);
    assert_eq!(report.reason.as_deref(), Some("store_unavailable"));
    assert_eq!(report.workers.sqlite.state, WorkerHealthState::Failed);

    // With SQLite attached but no BYOK configured: still 200 OK (ready: true), llm.configured: false.
    let (_dir, store) = temp_store();
    let no_byok_state = RuntimeApiState::with_sqlite_store(bus, store);
    let no_byok_router = store_api_test_router(no_byok_state);
    let resp = no_byok_router
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("ready without byok");
    assert_eq!(resp.status(), StatusCode::OK);
    let report: ReadinessReport = response_json(resp).await;
    assert!(report.ready);
    assert_eq!(report.status, ReadinessStatus::Ready);
    assert!(!report.capabilities.llm.configured);
}

#[tokio::test]
async fn secure_router_keeps_live_public_and_protects_ready_behind_session_auth() {
    let (_dir, store) = temp_store();
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let sqlite_service = state.sqlite_service().expect("sqlite service");
    let salt = [7u8; 16];
    let hash = krewos_runtime::auth::hash_password("correct-horse-battery-staple", &salt)
        .expect("hash password");
    let auth_config =
        AuthConfig::new("admin", &hash, "http://localhost:3000").expect("auth config");
    let auth = Arc::new(AuthService::with_sqlite_service(
        auth_config,
        sqlite_service,
        Arc::new(SystemClock),
    ));
    let app = secure_router(store_api_test_router(state), auth.clone());

    // Public liveness probes succeed without session cookie.
    for path in ["/api/health", "/api/health/live"] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .expect("public health");
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
    }

    // `/api/health/ready` requires authentication (401 without session cookie).
    let unauth_ready = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .header(header::HOST, "localhost:3000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("unauth ready");
    assert_eq!(unauth_ready.status(), StatusCode::UNAUTHORIZED);

    // Log in via POST /login and extract the session cookie.
    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::HOST, "localhost:3000")
                .header(header::ORIGIN, "http://localhost:3000")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "username=admin&password=correct-horse-battery-staple",
                ))
                .unwrap(),
        )
        .await
        .expect("login response");
    assert_eq!(login_resp.status(), StatusCode::SEE_OTHER);
    let set_cookie = login_resp
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .expect("set-cookie header");
    let cookie_pair = set_cookie.split(';').next().expect("cookie pair");

    let auth_ready = app
        .oneshot(
            Request::builder()
                .uri("/api/health/ready")
                .header(header::HOST, "localhost:3000")
                .header(header::COOKIE, cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("auth ready");
    assert_eq!(auth_ready.status(), StatusCode::OK);
}

#[tokio::test]
async fn ready_reports_mcp_failed_server_as_degraded_without_blocking_readiness() {
    let (_dir, store) = temp_store();
    let servers = vec![ResolvedMcpServer {
        name: "broken_stdio".to_string(),
        endpoint: McpServerEndpoint::Stdio {
            command: "/nonexistent/krewos-missing-binary-xyz".to_string(),
            args: Vec::new(),
            env: Default::default(),
        },
        approved_tools: None,
    }];
    let settings = McpClientSettings {
        connect_timeout: McpConnectTimeout::new(Duration::from_millis(200)),
        ..McpClientSettings::default()
    };
    let mcp_client = Arc::new(
        krewos_runtime::McpTransportClient::connect_catalog(servers, settings)
            .expect("connect catalog"),
    );
    assert!(mcp_client.is_empty());

    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store)
        .with_mcp_transport_client(Some(mcp_client))
        .with_shell_exec_config(Some(ShellExecConfig::new(
            SandboxIdentity::Inherit,
            crate::test_temp_dir(),
        )));
    let report = state.readiness_report().await;
    assert!(report.ready);
    assert_eq!(report.status, ReadinessStatus::Degraded);
    assert!(report.capabilities.shell_exec.enabled);
    assert_eq!(report.capabilities.mcp.configured_servers, 1);
    assert_eq!(report.capabilities.mcp.connected_servers, 0);
    assert_eq!(report.capabilities.mcp.servers.len(), 1);
    assert_eq!(report.capabilities.mcp.servers[0].name, "broken_stdio");
    assert_eq!(
        report.capabilities.mcp.servers[0].status,
        McpServerHealthStatus::ConnectFailed
    );
}

#[tokio::test]
async fn shutting_down_refuses_new_turns_and_retries_with_503_and_closes_sse_streams() {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("create agent");
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        store,
    );
    let router = store_api_test_router(state.clone());

    // Open an SSE stream before shutdown begins.
    let sse_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("sse response");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.into_body().into_data_stream();

    // Initiate shutdown.
    state.begin_shutdown();

    // The SSE stream must terminate promptly instead of hanging forever.
    let next_chunk = tokio::time::timeout(Duration::from_secs(2), sse_stream.next())
        .await
        .expect("sse stream should close within timeout");
    assert!(
        next_chunk.is_none(),
        "expected SSE stream EOF on shutdown, got {next_chunk:?}"
    );

    // POST /api/turns is rejected with 503 shutting_down and Retry-After: 1.
    let turn_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "agent_id": ada.id,
                        "message": "hello during shutdown"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("post turn response");
    assert_eq!(turn_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        turn_resp
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    let err_json: serde_json::Value = response_json(turn_resp).await;
    assert_eq!(
        err_json.get("error").and_then(|v| v.as_str()),
        Some("shutting_down")
    );

    // POST /api/turns/:id/retry is also rejected with 503 shutting_down.
    let retry_resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns/turn-123/retry")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("retry response");
    assert_eq!(retry_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let retry_json: serde_json::Value = response_json(retry_resp).await;
    assert_eq!(
        retry_json.get("error").and_then(|v| v.as_str()),
        Some("shutting_down")
    );
}

#[tokio::test]
async fn graceful_shutdown_drains_in_flight_dm_turn_when_within_timeout() {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("create agent");
    let base_url =
        spawn_delayed_llm_server(Duration::from_millis(120), "completed before deadline").await;
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        base_url,
        "gpt-test",
        store,
    );
    let router = store_api_test_router(state.clone());

    let turn_task = tokio::spawn({
        let router = router.clone();
        let agent_id = ada.id.clone();
        async move {
            router
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/turns")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({
                                "agent_id": agent_id,
                                "message": "please finish cleanly"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .expect("turn response")
        }
    });

    // Wait until the DM turn is tracked as in-flight.
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.lifecycle().in_flight_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("turn should enter in-flight state");

    let report = state.shutdown_with_timeout(Duration::from_secs(2)).await;
    assert!(report.drained_in_time);
    assert_eq!(report.aborted_in_flight_tasks, 0);
    assert_eq!(report.interrupted_turns_recovered, 0);

    let resp = turn_task.await.expect("join turn task");
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn graceful_shutdown_aborts_stuck_in_flight_turn_and_recovers_sqlite_state_on_timeout() {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("create agent");
    let base_url = spawn_delayed_llm_server(Duration::from_secs(30), "never finishes").await;
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        base_url,
        "gpt-test",
        store,
    );
    let router = store_api_test_router(state.clone());

    let _turn_task = tokio::spawn({
        let router = router.clone();
        let agent_id = ada.id.clone();
        async move {
            let _ = router
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/turns")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({
                                "agent_id": agent_id,
                                "message": "stuck turn"
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await;
        }
    });

    // Wait until the turn is persisted as `running` in SQLite.
    let store_arc = state.sqlite_store().expect("store arc").clone();
    let dm_thread_id = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(tid) = {
                let guard = store_arc.lock().expect("lock");
                guard
                    .agent_dm_thread(&ada.id)
                    .ok()
                    .flatten()
                    .map(|t| t.id)
                    .filter(|tid| guard.has_active_turn_on_thread(tid).unwrap_or(false))
            } {
                break tid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("turn should be running in sqlite");

    // Also put a dream job in `running` state to verify shutdown resets it.
    let ada_id = AgentId::parse(&ada.id).expect("agent id");
    {
        let guard = store_arc.lock().expect("lock");
        guard
            .put_dream_job(&DreamJobRow {
                agent: ada_id.clone(),
                status: DreamJobStatus::Running,
                due_at_ms: 0,
                first_requested_at_ms: 100,
                attempts: 1,
                conflicts: 0,
                rerun: false,
                last_error_code: None,
            })
            .expect("put dream job");
    }

    let report = state.shutdown_with_timeout(Duration::from_millis(80)).await;
    assert!(!report.drained_in_time);
    assert!(report.aborted_in_flight_tasks >= 1);
    assert_eq!(report.interrupted_turns_recovered, 1);
    assert_eq!(report.reset_dream_jobs, 1);

    let guard = store_arc.lock().expect("lock");
    assert!(
        !guard
            .has_active_turn_on_thread(&dm_thread_id)
            .expect("active check"),
        "interrupted turn must no longer be running"
    );
    let dream_job = guard
        .get_dream_job(&ada_id)
        .expect("get dream job")
        .expect("dream job exists");
    assert_eq!(dream_job.status, DreamJobStatus::Pending);
}

#[tokio::test]
async fn shutdown_freezes_queued_group_turns_leaving_them_queued_for_next_startup() {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    let base_url = spawn_delayed_llm_server(Duration::from_millis(150), "group reply").await;
    let state = RuntimeApiState::with_server_byok_openai_compat_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        base_url,
        "gpt-test",
        store,
    );
    let router = store_api_test_router(state.clone());

    for msg in ["@Ada first", "@Ada second"] {
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/turns")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "thread_id": group.id,
                            "message": msg
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .expect("enqueue group turn");
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }

    // Wait until turn 1 is in-flight, then initiate shutdown with enough drain time for turn 1 to finish.
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.lifecycle().in_flight_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first group turn should start");

    let report = state.shutdown_with_timeout(Duration::from_secs(3)).await;
    assert!(report.drained_in_time);

    // Turn 2 must still be `queued` in SQLite (not popped after shutdown began).
    let store_arc = state.sqlite_store().expect("store").clone();
    let queued = store_arc
        .lock()
        .expect("lock")
        .list_queued_group_turns()
        .expect("list queued");
    assert_eq!(
        queued.len(),
        1,
        "second group turn should remain queued in SQLite for next startup"
    );
    assert_eq!(queued[0].user_body, "@Ada second");
}

#[tokio::test]
async fn supervised_dream_worker_restarts_after_panic_resets_running_job_and_caps_after_max_failures()
 {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("ada");
    let ada_id = AgentId::parse(&ada.id).expect("agent id");

    // Put a running dream job in SQLite to verify panic cleanup resets it to Pending.
    store
        .put_dream_job(&DreamJobRow {
            agent: ada_id.clone(),
            status: DreamJobStatus::Running,
            due_at_ms: i64::MAX,
            first_requested_at_ms: 100,
            attempts: 1,
            conflicts: 0,
            rerun: false,
            last_error_code: None,
        })
        .expect("put dream job");

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        store,
    );

    // Inject 1 panic before spawning the dream worker.
    dream_test_inject_pass_panics(&state, 1);
    let _worker = spawn_dream_worker(state.clone());

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snap = state
                .lifecycle()
                .worker_snapshot(SupervisedWorkerKind::DreamWorker);
            if snap.restart_count >= 1 && snap.state == WorkerHealthState::Degraded {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("dream worker should record panic and restart in degraded state");

    let report = state.readiness_report().await;
    assert!(report.ready);
    assert_eq!(report.status, ReadinessStatus::Degraded);
    assert_eq!(report.workers.dream_worker.restart_count, 1);
    assert_eq!(
        report.workers.dream_worker.state,
        WorkerHealthState::Degraded
    );

    let store_arc = state.sqlite_store().expect("store");
    let row = store_arc
        .lock()
        .expect("lock")
        .get_dream_job(&ada_id)
        .expect("get dream job")
        .expect("exists");
    assert_eq!(row.status, DreamJobStatus::Pending);

    // Now inject MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES panics and verify it caps at Failed.
    dream_test_inject_pass_panics(&state, MAX_SUPERVISED_WORKER_CONSECUTIVE_FAILURES);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let snap = state
                .lifecycle()
                .worker_snapshot(SupervisedWorkerKind::DreamWorker);
            if snap.state == WorkerHealthState::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("dream worker should transition to Failed after max consecutive panics");

    let _ = state.shutdown_with_timeout(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn group_turn_worker_recovers_from_turn_panic_marks_turn_failed_and_drains_remaining_queue() {
    let (_dir, store) = temp_store();
    let ada = store.create_agent("Ada").expect("ada");
    let bob = store.create_agent("Bob").expect("bob");
    let (group, _) = store
        .create_group_thread(&[ada.id.clone(), bob.id.clone()])
        .expect("group");

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", "sk-test"),
        store,
    )
    .with_ingress_stub_sequential_replies(vec![" Ada reply on second turn ".to_string()]);
    let router = store_api_test_router(state.clone());

    // Force the first group turn execution to panic after claiming the turn in SQLite.
    group_turn_test_inject_panics(&state, 1);

    let resp1 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "thread_id": group.id,
                        "message": "@Ada first turn panics"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("turn 1");
    assert_eq!(resp1.status(), StatusCode::ACCEPTED);
    let body1: serde_json::Value = response_json(resp1).await;
    let turn1_id = body1["accepted"]["turn_id"]
        .as_str()
        .expect("turn1_id")
        .to_string();

    let resp2 = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/turns")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "thread_id": group.id,
                        "message": "@Ada second turn succeeds"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("turn 2");
    assert_eq!(resp2.status(), StatusCode::ACCEPTED);
    let body2: serde_json::Value = response_json(resp2).await;
    let turn2_id = body2["accepted"]["turn_id"]
        .as_str()
        .expect("turn2_id")
        .to_string();

    state.flush_group_turn_queues().await;

    let store_arc = state.sqlite_store().expect("store");
    let (turn1, turn2) = {
        let guard = store_arc.lock().expect("lock");
        (
            guard
                .get_turn(&turn1_id)
                .expect("get turn1")
                .expect("turn1 exists"),
            guard
                .get_turn(&turn2_id)
                .expect("get turn2")
                .expect("turn2 exists"),
        )
    };
    assert_eq!(
        turn1.status,
        TurnStatus::Failed,
        "panicked group turn must be marked failed in SQLite"
    );
    assert_eq!(
        turn2.status,
        TurnStatus::Completed,
        "subsequent queued group turn on the same thread must still execute and complete"
    );

    let report = state.readiness_report().await;
    assert!(report.ready);
    assert_eq!(report.status, ReadinessStatus::Degraded);
    assert_eq!(report.workers.group_turn_workers.restart_count, 1);
    assert_eq!(
        report.workers.group_turn_workers.state,
        WorkerHealthState::Degraded
    );
}

#[tokio::test]
async fn sqlite_worker_panic_marks_runtime_unhealthy_and_initiates_shutdown() {
    let (_dir, store) = temp_store();
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let service = state.sqlite_service().expect("sqlite service");

    // Submit a panicking closure to the SQLite worker thread.
    let res = service
        .submit(|_store| -> Result<(), StoreError> {
            panic!("simulated catastrophic sqlite job panic");
        })
        .expect("submit")
        .await;
    assert!(matches!(res, Err(StoreError::Unavailable)));
    assert!(service.is_worker_failed());
    assert!(state.is_shutting_down());

    let report = state.readiness_report().await;
    assert!(!report.ready);
    assert_eq!(report.status, ReadinessStatus::NotReady);
    assert_eq!(report.reason.as_deref(), Some("sqlite_worker_failed"));
    assert_eq!(report.workers.sqlite.state, WorkerHealthState::Failed);

    let router = store_api_test_router(state);
    let live_resp = router
        .oneshot(
            Request::builder()
                .uri("/api/health/live")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("live response");
    assert_eq!(live_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn accept_helpers_stay_imported_for_compile_check() {
    let _ = std::mem::size_of::<AcceptDmTurnInput<'_>>();
    let _ = std::mem::size_of::<AcceptGroupTurnInput<'_>>();
    let _ = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
}
