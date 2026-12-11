//! Authentication boundaries use a manual clock, deterministic tokens and a temporary database.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    routing::get,
};
use krewos_runtime::{
    auth::{AuthConfig, AuthError, AuthService, TokenSource, secure_router},
    clock::ManualClock,
    store::SqliteStore,
};
use tower::ServiceExt;

#[derive(Default)]
struct Tokens(std::sync::atomic::AtomicU8);
impl TokenSource for Tokens {
    fn generate(&self) -> Result<[u8; 32], AuthError> {
        Ok([self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed); 32])
    }
}

fn fixture() -> (tempfile::TempDir, Arc<AuthService>, Arc<ManualClock>) {
    let dir = tempfile::tempdir().expect("fixture");
    let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
    store.migrate().expect("migrate");
    let salt = SaltString::encode_b64(b"deterministic-test-salt").expect("salt");
    let hash = Argon2::default()
        .hash_password(b"fixture-password", &salt)
        .expect("hash")
        .to_string();
    let config = AuthConfig::new("owner", &hash, "http://127.0.0.1:3000").expect("config");
    let clock = Arc::new(ManualClock::at_unix_secs(1000));
    let auth = Arc::new(AuthService::with_token_source(
        config,
        Arc::new(Mutex::new(store)),
        clock.clone(),
        Arc::new(Tokens::default()),
    ));
    (dir, auth, clock)
}

#[tokio::test]
async fn direct_api_and_html_access_require_a_session() {
    let (_dir, auth, _clock) = fixture();
    let router = secure_router(
        Router::new()
            .route("/api/private", get(|| async { "private" }))
            .route("/", get(|| async { "private" })),
        auth,
    );
    for path in ["/api/private", "/"] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(
            response.status(),
            if path.starts_with("/api/") {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::SEE_OTHER
            }
        );
    }
}

#[tokio::test]
async fn session_authentication_expiry_logout_and_csrf_are_enforced() {
    let (_dir, auth, clock) = fixture();
    assert!(auth.login("owner", "wrong").is_err());
    let token = auth.login("owner", "fixture-password").expect("login");
    assert!(auth.authenticate(token.expose()).expect("authenticate"));
    let router = secure_router(
        Router::new().route(
            "/api/private",
            get(|| async { "private" }).post(|| async { "changed" }),
        ),
        auth.clone(),
    );
    for (method, origin, expected) in [
        ("GET", None, StatusCode::OK),
        ("POST", None, StatusCode::FORBIDDEN),
        ("POST", Some("https://evil.example"), StatusCode::FORBIDDEN),
        ("POST", Some("http://127.0.0.1:3000"), StatusCode::OK),
    ] {
        let mut request = Request::builder()
            .method(method)
            .uri("/api/private")
            .header("cookie", format!("krewos_session={}", token.expose()));
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(response.status(), expected);
    }
    auth.logout(token.expose()).expect("logout");
    assert!(!auth.authenticate(token.expose()).expect("revoked"));
    let token = auth
        .login("owner", "fixture-password")
        .expect("login again");
    clock.advance(Duration::from_secs(12 * 3600));
    assert!(!auth.authenticate(token.expose()).expect("expired"));
}

#[test]
fn login_attempts_are_bounded_and_tokens_are_not_stored_in_plaintext() {
    let (dir, auth, clock) = fixture();
    let token = auth.login("owner", "fixture-password").expect("login");
    let bytes = std::fs::read(dir.path().join("test.sqlite")).expect("database");
    assert!(
        !bytes
            .windows(token.expose().len())
            .any(|chunk| chunk == token.expose().as_bytes())
    );
    for _ in 0..5 {
        assert!(auth.login("owner", "wrong").is_err());
    }
    assert!(matches!(
        auth.login("owner", "fixture-password"),
        Err(AuthError::RateLimited)
    ));
    clock.advance(Duration::from_secs(60));
    assert!(auth.login("owner", "fixture-password").is_ok());
}

#[tokio::test]
async fn login_form_requires_origin_and_sets_a_private_session_cookie() {
    let (_dir, auth, _clock) = fixture();
    let router = secure_router(Router::new(), auth);
    for (origin, expected) in [
        (None, StatusCode::FORBIDDEN),
        (Some("http://127.0.0.1:3000"), StatusCode::SEE_OTHER),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/login")
            .header("content-type", "application/x-www-form-urlencoded");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = router
            .clone()
            .oneshot(
                request
                    .body(Body::from("username=owner&password=fixture-password"))
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), expected);
        if expected == StatusCode::SEE_OTHER {
            let cookie = response.headers()["set-cookie"].to_str().expect("cookie");
            assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
            assert_eq!(response.headers()["location"], "/");
        }
    }
}

#[test]
fn password_hash_generation_produces_a_verifiable_argon2id_hash() {
    let hash =
        krewos_runtime::auth::hash_password("a long fixture password", &[7; 16]).expect("hash");
    assert!(hash.starts_with("$argon2id$"));
    use argon2::{PasswordHash, PasswordVerifier};
    let parsed = PasswordHash::new(&hash).expect("PHC");
    assert!(
        Argon2::default()
            .verify_password(b"a long fixture password", &parsed)
            .is_ok()
    );
    assert!(krewos_runtime::auth::hash_password("", &[7; 16]).is_err());
}

#[tokio::test]
async fn container_liveness_does_not_require_the_external_browser_host() {
    let (_dir, _auth, clock) = fixture();
    let dir = tempfile::tempdir().expect("fixture");
    let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
    store.migrate().expect("migrate");
    let hash = krewos_runtime::auth::hash_password("fixture-password", &[7; 16]).expect("hash");
    let config = AuthConfig::new("owner", &hash, "https://krewos.example").expect("config");
    let auth = Arc::new(AuthService::with_token_source(
        config,
        Arc::new(Mutex::new(store)),
        clock,
        Arc::new(Tokens::default()),
    ));
    let router = secure_router(
        Router::new().route("/api/health", get(|| async { "ok" })),
        auth,
    );
    let response = router
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .header("host", "127.0.0.1:3000")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
}

#[test]
fn sessions_survive_restart_but_not_a_credentials_change() {
    let dir = tempfile::tempdir().expect("fixture");
    let path = dir.path().join("test.sqlite");
    let clock = Arc::new(ManualClock::at_unix_secs(1000));
    let hash = krewos_runtime::auth::hash_password("fixture-password", &[7; 16]).expect("hash");
    let service = |hash: &str| {
        let store = SqliteStore::open(&path).expect("store");
        store.migrate().expect("migrate");
        AuthService::with_token_source(
            AuthConfig::new("owner", hash, "https://krewos.example").expect("config"),
            Arc::new(Mutex::new(store)),
            clock.clone(),
            Arc::new(Tokens::default()),
        )
    };
    let before = service(&hash);
    let token = before.login("owner", "fixture-password").expect("login");
    drop(before);
    assert!(
        service(&hash)
            .authenticate(token.expose())
            .expect("restored session")
    );
    let changed = krewos_runtime::auth::hash_password("changed-password", &[8; 16]).expect("hash");
    assert!(
        !service(&changed)
            .authenticate(token.expose())
            .expect("invalidated session")
    );
}

#[test]
fn invalid_or_excessive_argon2_parameters_refuse_configuration() {
    let hash = krewos_runtime::auth::hash_password("fixture-password", &[7; 16]).expect("hash");
    for parameters in ["m=1,t=0,p=0", "m=1048576,t=2,p=1"] {
        let invalid = hash.replacen("m=19456,t=2,p=1", parameters, 1);
        assert_ne!(hash, invalid);
        assert!(AuthConfig::new("owner", &invalid, "https://krewos.example").is_err());
    }
}

#[tokio::test]
async fn auth_service_with_sqlite_service_refuses_when_queue_saturated() {
    use krewos_runtime::{QueueCapacity, SqliteService};
    use std::sync::Barrier;

    let dir = tempfile::tempdir().expect("fixture");
    let store = SqliteStore::open(dir.path().join("test.sqlite")).expect("store");
    store.migrate().expect("migrate");
    let clock = Arc::new(ManualClock::at_unix_secs(1000));
    let hash = krewos_runtime::auth::hash_password("fixture-password", &[7; 16]).expect("hash");
    let config = AuthConfig::new("owner", &hash, "https://krewos.example").expect("config");
    let sqlite_service = SqliteService::start(
        Arc::new(Mutex::new(store)),
        QueueCapacity::new(1).expect("capacity"),
    )
    .expect("sqlite service");
    let auth = Arc::new(AuthService::with_sqlite_service_and_token_source(
        config,
        sqlite_service.clone(),
        clock,
        Arc::new(Tokens::default()),
    ));
    let token = auth.login("owner", "fixture-password").expect("login");
    let router = secure_router(
        Router::new().route("/api/protected", get(|| async { "secret" })),
        auth,
    );

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let entered_worker = Arc::clone(&entered);
    let release_worker = Arc::clone(&release);
    let running = sqlite_service
        .submit(move |_store| {
            entered_worker.wait();
            release_worker.wait();
            Ok(())
        })
        .expect("admit running");
    tokio::task::spawn_blocking(move || {
        entered.wait();
    })
    .await
    .expect("worker entered");
    let queued = sqlite_service
        .submit(|_store| Ok(()))
        .expect("admit queued");

    let response = router
        .oneshot(
            Request::builder()
                .uri("/api/protected")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    release.wait();
    running.await.expect("running");
    queued.await.expect("queued");
}

#[tokio::test]
async fn login_page_and_failed_submissions_render_styled_cosmos_html_and_allow_fonts_and_favicon() {
    use http_body_util::BodyExt;
    use krewos_web::meridian::{FAVICON_PATH, MONO_FONT_PATH, TEXT_FONT_PATH};
    use krewos_web::orrery::{THREE_CORE_PATH, THREE_MODULE_PATH};
    use krewos_web::shell_progressive::SHELL_PROGRESSIVE_SCRIPT_PATH;
    use krewos_web::terminal::{
        XTERM_CSS_PATH, XTERM_FIT_PATH, XTERM_MODULE_PATH, XTERM_UNICODE11_PATH,
    };

    let (_dir, auth, _clock) = fixture();
    let router = secure_router(
        Router::new()
            .route(FAVICON_PATH, get(|| async { "svg" }))
            .route(TEXT_FONT_PATH, get(|| async { "ttf" }))
            .route(MONO_FONT_PATH, get(|| async { "ttf" }))
            .route(THREE_MODULE_PATH, get(|| async { "js" }))
            .route(THREE_CORE_PATH, get(|| async { "js" }))
            .route(XTERM_MODULE_PATH, get(|| async { "js" }))
            .route(XTERM_FIT_PATH, get(|| async { "js" }))
            .route(XTERM_UNICODE11_PATH, get(|| async { "js" }))
            .route(XTERM_CSS_PATH, get(|| async { "css" }))
            .route(SHELL_PROGRESSIVE_SCRIPT_PATH, get(|| async { "js" })),
        auth,
    );

    // Public assets needed by `/login` (including 3D engine & xterm assets) must load without a session cookie.
    for asset in [
        FAVICON_PATH,
        TEXT_FONT_PATH,
        MONO_FONT_PATH,
        THREE_MODULE_PATH,
        THREE_CORE_PATH,
        XTERM_MODULE_PATH,
        XTERM_FIT_PATH,
        XTERM_UNICODE11_PATH,
        XTERM_CSS_PATH,
        SHELL_PROGRESSIVE_SCRIPT_PATH,
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(asset)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK, "GET {asset}");
    }

    // GET /login serves the styled KrewOS login ritual (defaulting Helios to Hue 180 when no agent exists).
    let get_login = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(get_login.status(), StatusCode::OK);
    let get_bytes = get_login
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let get_html = String::from_utf8(get_bytes.to_vec()).expect("utf-8");
    assert!(get_html.contains("class=\"login\""), "{get_html}");
    assert!(
        get_html.contains("data-inscription=\"KrewOS\"")
            && get_html.contains("data-inscription=\"Sign in\"")
            && get_html.contains("--sigil-hue:180;")
            && get_html.contains("&quot;hue&quot;:180"),
        "{get_html}"
    );

    // Failed POST /login returns 401 HTML with alert, aria-invalid, and escaped username (never password).
    let wrong = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header("origin", "http://127.0.0.1:3000")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(
                    "username=owner%3Ctag%3E&password=secret-wrong-pass",
                ))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    assert!(
        wrong.headers()["content-type"]
            .to_str()
            .expect("content-type")
            .starts_with("text/html"),
        "failed form login must render HTML, not raw JSON"
    );
    let wrong_bytes = wrong.into_body().collect().await.expect("body").to_bytes();
    let wrong_html = String::from_utf8(wrong_bytes.to_vec()).expect("utf-8");
    assert!(wrong_html.contains("role=\"alert\""), "{wrong_html}");
    assert!(wrong_html.contains("aria-invalid=\"true\""), "{wrong_html}");
    assert!(
        wrong_html.contains("owner&lt;tag&gt;"),
        "submitted username preserved and escaped: {wrong_html}"
    );
    assert!(
        !wrong_html.contains("secret-wrong-pass"),
        "submitted password must never be echoed: {wrong_html}"
    );

    // Exhaust remaining attempts (4 more after the 1st above) and verify 429 HTML + Retry-After.
    for _ in 0..4 {
        let _ = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login")
                    .header("origin", "http://127.0.0.1:3000")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from("username=owner&password=wrong"))
                    .expect("request"),
            )
            .await
            .expect("response");
    }
    let limited = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header("origin", "http://127.0.0.1:3000")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from("username=owner&password=fixture-password"))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers()["retry-after"], "60");
    assert!(
        limited.headers()["content-type"]
            .to_str()
            .expect("content-type")
            .starts_with("text/html")
    );
    let limited_bytes = limited
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let limited_html = String::from_utf8(limited_bytes.to_vec()).expect("utf-8");
    assert!(limited_html.contains("role=\"alert\""), "{limited_html}");
    assert!(
        limited_html.contains("data-login-error=\"rate_limited\""),
        "{limited_html}"
    );
}

#[tokio::test]
async fn get_api_auth_session_verifies_cookie_for_reverse_proxy_subrequests() {
    let (_dir, auth, _clock) = fixture();
    let token = auth.login("owner", "fixture-password").expect("login");
    let router = secure_router(Router::new(), auth.clone());

    // Missing cookie -> 401
    let unauth = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Invalid cookie -> 401
    let invalid = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header("cookie", "krewos_session=deadbeef")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);

    // Valid session cookie -> 204 No Content
    let valid = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(valid.status(), StatusCode::NO_CONTENT);

    // Revoked session cookie -> 401
    auth.logout(token.expose()).expect("logout");
    let revoked = router
        .oneshot(
            Request::builder()
                .uri("/api/auth/session")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn ca_crt_is_public_while_browser_routes_require_session_authentication() {
    let (_dir, auth, _clock) = fixture();
    let token = auth.login("owner", "fixture-password").expect("login");
    let router = secure_router(
        krewos_runtime::container_supervisor::browser_and_tls_router(),
        auth.clone(),
    );

    // 1. Unauthenticated GET /ca.crt bypasses session redirect (returns 404 when no CA file is configured)
    let ca_unauth = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ca.crt")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(ca_unauth.status(), StatusCode::NOT_FOUND);

    // 2. Unauthenticated GET /browser/ and /browser/stream redirect to /login (303 See Other)
    for path in ["/browser", "/browser/", "/browser/stream"] {
        let unauth = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(unauth.status(), StatusCode::SEE_OTHER, "path: {path}");
        assert_eq!(
            unauth
                .headers()
                .get(axum::http::header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/login")
        );
    }

    // 3. Authenticated GET /browser redirects to /browser/, and GET /browser/ serves BROWSER_STREAM_INDEX_HTML
    let br_redirect = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/browser")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(br_redirect.status(), StatusCode::PERMANENT_REDIRECT);

    let br_index = router
        .oneshot(
            Request::builder()
                .uri("/browser/")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(br_index.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(br_index.into_body(), 64 * 1024)
        .await
        .expect("body");
    let body_text = String::from_utf8(body_bytes.to_vec()).expect("utf8");
    assert!(body_text.contains("createImageBitmap") && body_text.contains("/browser/stream"));
}

#[tokio::test]
async fn terminal_websocket_upgrade_requires_session_cookie_and_exact_origin() {
    let (_dir, auth, _clock) = fixture();
    let token = auth.login("owner", "fixture-password").expect("login");
    let ws_path = "/api/agents/ash/terminal/tabs/main/ws";
    let router = secure_router(Router::new().route(ws_path, get(|| async { "ok" })), auth);

    // 1. Missing session cookie on WebSocket upgrade -> 401 Unauthorized
    let no_cookie = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(ws_path)
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("origin", "http://127.0.0.1:3000")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(no_cookie.status(), StatusCode::UNAUTHORIZED);

    // 2. Valid cookie with wrong Origin on WebSocket upgrade -> 403 Forbidden
    let bad_origin = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(ws_path)
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("origin", "https://evil.example")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // 3. Valid cookie with matching Origin passes auth middleware
    let valid = router
        .oneshot(
            Request::builder()
                .uri(ws_path)
                .header("connection", "upgrade")
                .header("upgrade", "websocket")
                .header("origin", "http://127.0.0.1:3000")
                .header("cookie", format!("krewos_session={}", token.expose()))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(valid.status(), StatusCode::OK);
}
