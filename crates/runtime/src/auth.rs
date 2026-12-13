//! Single-user authentication. No loopback, proxy-header or agent-tool authentication bypass.
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    clock::{Clock, unix_millis},
    store::{SqliteStore, StoreError},
    store_service::{QueueCapacity, SqliteService},
};

const SESSION_TTL_MS: i64 = 12 * 3600 * 1000;
const MAX_ATTEMPTS: usize = 5;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("invalid authentication configuration: {0}")]
    Config(&'static str),
    #[error("invalid username or password")]
    InvalidCredentials,
    #[error("too many sign-in attempts")]
    RateLimited,
    #[error("authentication storage unavailable")]
    Storage(#[from] StoreError),
    #[error("authentication state unavailable")]
    Unavailable,
    #[error("session entropy unavailable")]
    Entropy,
}

/// Generate a PHC value. The caller supplies OS entropy in production and fixed entropy in tests.
pub fn hash_password(password: &str, salt: &[u8; 16]) -> Result<String, AuthError> {
    if password.is_empty() || password.len() > 1024 {
        return Err(AuthError::Config("password must contain 1–1024 bytes"));
    }
    let salt = SaltString::encode_b64(salt).map_err(|_| AuthError::Entropy)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| AuthError::Unavailable)
}

pub struct AuthConfig {
    username: String,
    password_hash: String,
    origin: String,
    host: String,
    secure_cookie: bool,
    scope: [u8; 32],
}

impl AuthConfig {
    pub fn new(username: &str, password_hash: &str, origin: &str) -> Result<Self, AuthError> {
        if username.trim().is_empty() || username.len() > 128 {
            return Err(AuthError::Config("username must contain 1–128 bytes"));
        }
        let hash = PasswordHash::new(password_hash)
            .map_err(|_| AuthError::Config("password must be an Argon2id PHC hash"))?;
        if hash.algorithm.as_str() != "argon2id" || hash.hash.is_none() || hash.salt.is_none() {
            return Err(AuthError::Config("password must be an Argon2id PHC hash"));
        }
        let params = argon2::Params::try_from(&hash)
            .map_err(|_| AuthError::Config("invalid Argon2 parameters"))?;
        if params.m_cost() > 262_144 || params.t_cost() > 10 || params.p_cost() > 8 {
            return Err(AuthError::Config(
                "Argon2 parameters exceed the authentication resource limits",
            ));
        }
        let url = reqwest::Url::parse(origin)
            .map_err(|_| AuthError::Config("origin must be an absolute URL"))?;
        let loopback = url.host_str().is_some_and(|host| {
            matches!(host, "127.0.0.1" | "[::1]" | "::1" | "localhost")
                || host.ends_with(".localhost")
        });
        if (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            return Err(AuthError::Config(
                "origin requires HTTPS or loopback HTTP, without credentials or a path",
            ));
        }
        let origin = url.origin().ascii_serialization();
        let host = origin
            .split_once("://")
            .map(|(_, host)| host.to_owned())
            .ok_or(AuthError::Config("invalid origin"))?;
        let scope = Sha256::digest(format!("{username}\0{password_hash}\0{origin}")).into();
        Ok(Self {
            username: username.to_owned(),
            password_hash: password_hash.to_owned(),
            origin,
            host,
            secure_cookie: url.scheme() == "https",
            scope,
        })
    }

    pub fn from_env() -> Result<Self, AuthError> {
        let username = std::env::var("KREWOS_AUTH_USERNAME").unwrap_or_else(|_| "owner".into());
        let hash = std::env::var("KREWOS_AUTH_PASSWORD_HASH")
            .map_err(|_| AuthError::Config("KREWOS_AUTH_PASSWORD_HASH is required"))?;
        let origin = std::env::var("KREWOS_AUTH_ORIGIN")
            .map_err(|_| AuthError::Config("KREWOS_AUTH_ORIGIN is required"))?;
        Self::new(&username, &hash, &origin)
    }
}

/// Entropy source is injected in tests, rather than seeded production randomness.
pub trait TokenSource: Send + Sync {
    fn generate(&self) -> Result<[u8; 32], AuthError>;
}
struct OsTokens;
impl TokenSource for OsTokens {
    fn generate(&self) -> Result<[u8; 32], AuthError> {
        let mut bytes = [0; 32];
        getrandom::getrandom(&mut bytes).map_err(|_| AuthError::Entropy)?;
        Ok(bytes)
    }
}

/// Bearer material must never implement Debug, Serialize or appear in logs.
pub struct SessionToken(String);
impl SessionToken {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

pub struct AuthService {
    config: AuthConfig,
    store: Result<SqliteService, StoreError>,
    clock: Arc<dyn Clock>,
    tokens: Arc<dyn TokenSource>,
    attempts: Mutex<Vec<i64>>,
}

impl AuthService {
    pub fn new(config: AuthConfig, store: Arc<Mutex<SqliteStore>>, clock: Arc<dyn Clock>) -> Self {
        Self::with_token_source(config, store, clock, Arc::new(OsTokens))
    }

    pub fn with_token_source(
        config: AuthConfig,
        store: Arc<Mutex<SqliteStore>>,
        clock: Arc<dyn Clock>,
        tokens: Arc<dyn TokenSource>,
    ) -> Self {
        Self {
            config,
            store: SqliteService::start(store, QueueCapacity::default()),
            clock,
            tokens,
            attempts: Mutex::default(),
        }
    }

    pub fn with_sqlite_service(
        config: AuthConfig,
        store: SqliteService,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::with_sqlite_service_and_token_source(config, store, clock, Arc::new(OsTokens))
    }

    pub fn with_sqlite_service_and_token_source(
        config: AuthConfig,
        store: SqliteService,
        clock: Arc<dyn Clock>,
        tokens: Arc<dyn TokenSource>,
    ) -> Self {
        Self {
            config,
            store: Ok(store),
            clock,
            tokens,
            attempts: Mutex::default(),
        }
    }

    fn sqlite_service(&self) -> Result<&SqliteService, AuthError> {
        self.store
            .as_ref()
            .map_err(|error| AuthError::Storage(error.clone()))
    }

    pub fn login(&self, username: &str, password: &str) -> Result<SessionToken, AuthError> {
        let now = unix_millis(self.clock.now());
        {
            let mut attempts = self.attempts.lock().map_err(|_| AuthError::Unavailable)?;
            attempts.retain(|at| now.saturating_sub(*at) < 60_000);
            if attempts.len() >= MAX_ATTEMPTS {
                return Err(AuthError::RateLimited);
            }
        }
        if password.len() > 1024 {
            self.record_failed_attempt(now)?;
            return Err(AuthError::InvalidCredentials);
        }
        let hash =
            PasswordHash::new(&self.config.password_hash).map_err(|_| AuthError::Unavailable)?;
        let verified = Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok();
        if !verified || username != self.config.username {
            self.record_failed_attempt(now)?;
            return Err(AuthError::InvalidCredentials);
        }
        let bytes = self.tokens.generate()?;
        let token = SessionToken(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
        let digest: [u8; 32] = Sha256::digest(token.expose().as_bytes()).into();
        let scope = self.config.scope;
        let expires_at = now.saturating_add(SESSION_TTL_MS);
        self.sqlite_service()?.execute_blocking(move |store| {
            store.insert_auth_session(&digest, &scope, now, expires_at)
        })?;
        self.attempts
            .lock()
            .map_err(|_| AuthError::Unavailable)?
            .clear();
        Ok(token)
    }

    fn record_failed_attempt(&self, now: i64) -> Result<(), AuthError> {
        let mut attempts = self.attempts.lock().map_err(|_| AuthError::Unavailable)?;
        attempts.retain(|at| now.saturating_sub(*at) < 60_000);
        attempts.push(now);
        Ok(())
    }

    pub fn authenticate(&self, token: &str) -> Result<bool, AuthError> {
        if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let scope = self.config.scope;
        let now = unix_millis(self.clock.now());
        Ok(self
            .sqlite_service()?
            .execute_blocking(move |store| store.auth_session_valid(&digest, &scope, now))?)
    }

    pub fn logout(&self, token: &str) -> Result<(), AuthError> {
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        self.sqlite_service()?
            .execute_blocking(move |store| store.delete_auth_session(&digest))?;
        Ok(())
    }

    fn cookie(&self, token: &str, max_age: i64) -> String {
        format!(
            "krewos_session={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
            if self.config.secure_cookie {
                "; Secure"
            } else {
                ""
            }
        )
    }
}

fn session_cookie(request: &Request) -> Option<String> {
    let mut cookies = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(name, _)| *name == "krewos_session")
        .map(|(_, value)| value.to_owned());
    let token = cookies.next()?;
    cookies.next().is_none().then_some(token)
}

fn auth_error(error: AuthError) -> Response {
    let (status, code) = match error {
        AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, "invalid_credentials"),
        AuthError::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
        AuthError::Config(_)
        | AuthError::Storage(_)
        | AuthError::Unavailable
        | AuthError::Entropy => (
            StatusCode::SERVICE_UNAVAILABLE,
            "authentication_unavailable",
        ),
    };
    let mut response = crate::api_http_errors::api_error(status, code, code);
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    }
    response
}

/// Per-request session handle stored by `protect` so long-lived WebSocket upgrades can
/// periodically revalidate session validity against SQLite.
#[derive(Clone)]
pub struct VerifiedSessionHandle {
    auth: Arc<AuthService>,
    token: String,
}

impl VerifiedSessionHandle {
    pub(crate) async fn is_valid(&self) -> bool {
        matches!(
            check_session(self.auth.clone(), self.token.clone()).await,
            Ok(true)
        )
    }
}

async fn check_session(auth: Arc<AuthService>, token: String) -> Result<bool, AuthError> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(false);
    }
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let scope = auth.config.scope;
    let now = unix_millis(auth.clock.now());
    Ok(auth
        .sqlite_service()?
        .submit(move |store| store.auth_session_valid(&digest, &scope, now))?
        .await?)
}

// Allowlist the two static Leptos SSR bootstrap inline scripts without enabling `'unsafe-inline'`:
// 1. `__RESOLVED_RESOURCES=[];__SERIALIZED_ERRORS=[];__PENDING_RESOURCES=[];__RESOURCE_RESOLVERS=[];`
// 2. `__INCOMPLETE_CHUNKS=[];`
#[cfg(test)]
const LEPTOS_SSR_SCRIPT_HASHES: &str = "'sha256-2e+rGxtst+bbxdLf6Dp32aL0uyPdikvr0awq53hVU58=' 'sha256-PEoA+SZ6ZbFCusLsUEMftpXvTp6Abhw9kvgQnCC8l3U='";

const DEFAULT_CSP: &str = "default-src 'self'; script-src 'self' 'sha256-2e+rGxtst+bbxdLf6Dp32aL0uyPdikvr0awq53hVU58=' 'sha256-PEoA+SZ6ZbFCusLsUEMftpXvTp6Abhw9kvgQnCC8l3U='; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'self'; form-action 'self'";

fn browser_viewer_csp_header() -> &'static HeaderValue {
    static HEADER: OnceLock<HeaderValue> = OnceLock::new();
    HEADER.get_or_init(|| {
        let script_hash = crate::container_supervisor::BROWSER_STREAM_INDEX_HTML
            .split_once("<script type=\"module\">")
            .and_then(|(_, after)| after.split_once("</script>"))
            .map(|(script_body, _)| {
                let digest = Sha256::digest(script_body.as_bytes());
                format!("'sha256-{}'", BASE64_STANDARD.encode(digest))
            })
            .unwrap_or_default();
        let policy = format!(
            "default-src 'self'; script-src 'self' {script_hash}; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; frame-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors 'self'; form-action 'self'"
        );
        HeaderValue::from_str(&policy).unwrap_or_else(|_| HeaderValue::from_static(DEFAULT_CSP))
    })
}

fn apply_security_headers(response: &mut Response, path: &str) {
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        return;
    }
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        let csp = if path == crate::container_supervisor::BROWSER_INDEX_PATH
            || path == crate::container_supervisor::BROWSER_INDEX_HTML_PATH
        {
            browser_viewer_csp_header().clone()
        } else {
            HeaderValue::from_static(DEFAULT_CSP)
        };
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
}

async fn protect(
    State(auth): State<Arc<AuthService>>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    if matches!(
        path.as_str(),
        "/api/health" | "/api/health/live" | crate::container_supervisor::CA_CERT_ROUTE_PATH
    ) && *request.method() == Method::GET
    {
        return next.run(request).await;
    }
    let mut host_headers = request.headers().get_all(header::HOST).iter();
    if let Some(first_host) = host_headers.next()
        && (host_headers.next().is_some()
            || first_host.to_str().ok() != Some(auth.config.host.as_str()))
    {
        return crate::api_http_errors::api_error(
            StatusCode::BAD_REQUEST,
            "invalid_host",
            "invalid host",
        );
    }
    if let Some(authority) = request.uri().authority()
        && authority.as_str() != auth.config.host.as_str()
    {
        return crate::api_http_errors::api_error(
            StatusCode::BAD_REQUEST,
            "invalid_host",
            "invalid host",
        );
    }
    let is_websocket_upgrade = request
        .headers()
        .get(header::UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if (is_websocket_upgrade
        || !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ))
        && (request
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            != Some(auth.config.origin.as_str())
            || request
                .headers()
                .get("sec-fetch-site")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.eq_ignore_ascii_case("cross-site")))
    {
        return crate::api_http_errors::api_error(
            StatusCode::FORBIDDEN,
            "invalid_origin",
            "same-origin request required",
        );
    }
    if (path == "/login" && matches!(*request.method(), Method::GET | Method::POST))
        || (matches!(
            path.as_str(),
            krewos_web::meridian::FAVICON_PATH
                | krewos_web::meridian::TEXT_FONT_PATH
                | krewos_web::meridian::MONO_FONT_PATH
                | krewos_web::orrery::THREE_MODULE_PATH
                | krewos_web::orrery::THREE_CORE_PATH
                | krewos_web::terminal::XTERM_MODULE_PATH
                | krewos_web::terminal::XTERM_FIT_PATH
                | krewos_web::terminal::XTERM_UNICODE11_PATH
                | krewos_web::terminal::XTERM_CSS_PATH
                | krewos_web::shell_progressive::SHELL_PROGRESSIVE_SCRIPT_PATH
        ) && *request.method() == Method::GET)
    {
        let mut response = next.run(request).await;
        apply_security_headers(&mut response, &path);
        return response;
    }
    let token = match session_cookie(&request) {
        Some(token) => token,
        None => {
            return if path.starts_with("/api/") {
                auth_error(AuthError::InvalidCredentials)
            } else {
                Redirect::to("/login").into_response()
            };
        }
    };
    match check_session(auth.clone(), token.clone()).await {
        Ok(true) => {}
        Ok(false) => {
            return if path.starts_with("/api/") {
                auth_error(AuthError::InvalidCredentials)
            } else {
                Redirect::to("/login").into_response()
            };
        }
        Err(error) => return auth_error(error),
    }
    request.extensions_mut().insert(VerifiedSessionHandle {
        auth: auth.clone(),
        token: token.clone(),
    });
    let response = next.run(request).await;
    let mut response = if response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"text/event-stream"))
    {
        let (parts, body) = response.into_parts();
        let interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        let stream = futures::stream::unfold(
            (body.into_data_stream(), auth, token, interval),
            |(mut body, auth, token, mut interval)| async move {
                loop {
                    tokio::select! {
                        piece = body.next() => return piece.map(|piece| (piece, (body, auth, token, interval))),
                        _ = interval.tick() => {
                            if !matches!(check_session(auth.clone(), token.clone()).await, Ok(true)) { return None; }
                        }
                    }
                }
            },
        );
        Response::from_parts(parts, Body::from_stream(stream))
    } else {
        response
    };
    apply_security_headers(&mut response, &path);
    response
}

fn login_form_error(
    error: AuthError,
    username: &str,
    sun_persona: Option<&krewos_domain::persona::Persona>,
) -> Response {
    use krewos_web::login::{LoginAlert, login_page_with_sun_html};

    let (status, alert) = match error {
        AuthError::InvalidCredentials => (StatusCode::UNAUTHORIZED, LoginAlert::InvalidCredentials),
        AuthError::RateLimited => (StatusCode::TOO_MANY_REQUESTS, LoginAlert::RateLimited),
        AuthError::Config(_)
        | AuthError::Storage(_)
        | AuthError::Unavailable
        | AuthError::Entropy => (StatusCode::SERVICE_UNAVAILABLE, LoginAlert::Unavailable),
    };
    let mut response = (
        status,
        Html(login_page_with_sun_html(Some(alert), username, sun_persona)),
    )
        .into_response();
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    }
    response
}

async fn primary_agent_persona(auth: &AuthService) -> Option<krewos_domain::persona::Persona> {
    let service = auth.sqlite_service().ok()?;
    let job = service
        .submit(|store| Ok(store.list_agents()?.into_iter().next().map(|a| a.persona)))
        .ok()?;
    job.await.ok().flatten()
}

async fn login_get(State(auth): State<Arc<AuthService>>) -> Html<String> {
    let sun_persona = primary_agent_persona(&auth).await;
    Html(krewos_web::login::login_page_with_sun_html(
        None,
        "",
        sun_persona.as_ref(),
    ))
}

async fn login(State(auth): State<Arc<AuthService>>, body: axum::body::Bytes) -> Response {
    if body.len() > 4096 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let pairs: Vec<_> = form_urlencoded::parse(&body).collect();
    let field = |key: &str| {
        pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.to_string())
            .unwrap_or_default()
    };
    let username = field("username");
    let password = field("password");
    let submitted_username = username.clone();
    let service = auth.clone();
    match tokio::task::spawn_blocking(move || service.login(&username, &password)).await {
        Ok(Ok(token)) => {
            let mut response = Redirect::to("/").into_response();
            match HeaderValue::from_str(&auth.cookie(token.expose(), SESSION_TTL_MS / 1000)) {
                Ok(cookie) => {
                    response.headers_mut().insert(header::SET_COOKIE, cookie);
                    response
                }
                Err(_) => {
                    let sun_persona = primary_agent_persona(&auth).await;
                    login_form_error(
                        AuthError::Unavailable,
                        &submitted_username,
                        sun_persona.as_ref(),
                    )
                }
            }
        }
        Ok(Err(error)) => {
            let sun_persona = if matches!(error, AuthError::RateLimited) {
                None
            } else {
                primary_agent_persona(&auth).await
            };
            login_form_error(error, &submitted_username, sun_persona.as_ref())
        }
        Err(_) => {
            let sun_persona = primary_agent_persona(&auth).await;
            login_form_error(
                AuthError::Unavailable,
                &submitted_username,
                sun_persona.as_ref(),
            )
        }
    }
}

async fn logout_session(auth: &AuthService, token: &str) -> Result<(), AuthError> {
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    auth.sqlite_service()?
        .submit(move |store| store.delete_auth_session(&digest))?
        .await?;
    Ok(())
}

async fn logout(State(auth): State<Arc<AuthService>>, request: Request) -> Response {
    let Some(token) = session_cookie(&request) else {
        return auth_error(AuthError::InvalidCredentials);
    };
    match logout_session(&auth, &token).await {
        Ok(()) => {
            let mut response = Redirect::to("/login").into_response();
            if let Ok(cookie) = HeaderValue::from_str(&auth.cookie("", 0)) {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            response
        }
        Err(error) => auth_error(error),
    }
}

/// Apply at the production composition root; inner routers remain usable with hermetic fixtures.
pub fn secure_router(router: Router, auth: Arc<AuthService>) -> Router {
    router
        .merge(
            Router::new()
                .route("/login", get(login_get).post(login))
                .route("/logout", axum::routing::post(logout))
                .route(
                    "/api/auth/session",
                    get(|| async { StatusCode::NO_CONTENT }),
                )
                .with_state(auth.clone()),
        )
        .layer(middleware::from_fn_with_state(auth, protect))
        .layer(axum::extract::DefaultBodyLimit::max(2 * 1024 * 1024))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;
    use crate::clock::ManualClock;

    struct StaticTokens(std::sync::atomic::AtomicU8);
    impl TokenSource for StaticTokens {
        fn generate(&self) -> Result<[u8; 32], AuthError> {
            let b = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok([b; 32])
        }
    }

    fn test_auth() -> (tempfile::TempDir, Arc<AuthService>, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(dir.path().join("auth.sqlite")).expect("open");
        store.migrate().expect("migrate");
        let hash = hash_password("secret-pass", &[9u8; 16]).expect("hash");
        let cfg = AuthConfig::new("owner", &hash, "https://krewos.localhost:8443").expect("cfg");
        let clock = Arc::new(ManualClock::at_unix_secs(1_700_000_000));
        let svc = Arc::new(AuthService::with_token_source(
            cfg,
            Arc::new(Mutex::new(store)),
            clock,
            Arc::new(StaticTokens(std::sync::atomic::AtomicU8::new(0x42))),
        ));
        let token = svc.login("owner", "secret-pass").expect("login");
        (dir, svc, token.expose().to_string())
    }

    #[tokio::test]
    async fn websocket_upgrade_requires_exact_same_origin_even_on_get() {
        let (_dir, auth, token) = test_auth();
        let app = secure_router(
            Router::new().route("/browser/stream", get(|| async { StatusCode::OK })),
            auth,
        );

        // Missing Origin on WebSocket upgrade -> 403 Forbidden (CSWSH blocked)
        let missing_origin = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/browser/stream")
                    .header("host", "krewos.localhost:8443")
                    .header("upgrade", "websocket")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(missing_origin.status(), StatusCode::FORBIDDEN);

        // Same-site different-port Origin -> 403 Forbidden
        let cross_port = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/browser/stream")
                    .header("host", "krewos.localhost:8443")
                    .header("upgrade", "websocket")
                    .header("origin", "http://krewos.localhost:3000")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(cross_port.status(), StatusCode::FORBIDDEN);

        // Exact configured Origin -> 200 OK
        let exact_origin = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/browser/stream")
                    .header("host", "krewos.localhost:8443")
                    .header("upgrade", "websocket")
                    .header("origin", "https://krewos.localhost:8443")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(exact_origin.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn protect_rejects_mismatched_uri_authority_and_duplicate_host_headers() {
        let (_dir, auth, token) = test_auth();
        let app = secure_router(
            Router::new().route("/api/private", get(|| async { StatusCode::OK })),
            auth,
        );

        // HTTP/2 style URI authority without Host header must match auth.config.host
        let bad_authority = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("https://evil.example/api/private")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(bad_authority.status(), StatusCode::BAD_REQUEST);

        // Duplicate Host headers must be rejected
        let dup_host = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/private")
                    .header("host", "krewos.localhost:8443")
                    .header("host", "evil.example")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(dup_host.status(), StatusCode::BAD_REQUEST);

        // Sec-Fetch-Site: cross-site on state-changing requests -> 403 Forbidden
        let cross_site = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/private")
                    .header("host", "krewos.localhost:8443")
                    .header("origin", "https://krewos.localhost:8443")
                    .header("sec-fetch-site", "cross-site")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

        // Authenticated GET response receives baseline security headers
        let ok = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/private")
                    .header("host", "krewos.localhost:8443")
                    .header("cookie", format!("krewos_session={token}"))
                    .body(Body::empty())
                    .expect("req"),
            )
            .await
            .expect("resp");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            ok.headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            ok.headers()
                .get(header::X_FRAME_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );
        assert_eq!(
            ok.headers()
                .get(header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("same-origin")
        );
        let csp = ok
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .expect("csp header");
        assert!(csp.contains("font-src 'self' data:"), "{csp}");
        assert!(csp.contains(LEPTOS_SSR_SCRIPT_HASHES), "{csp}");
        assert!(
            !csp.contains("'unsafe-inline'") || csp.contains("style-src 'self' 'unsafe-inline'")
        );
        for (script, expected) in [
            (
                "__RESOLVED_RESOURCES=[];__SERIALIZED_ERRORS=[];__PENDING_RESOURCES=[];__RESOURCE_RESOLVERS=[];",
                "'sha256-2e+rGxtst+bbxdLf6Dp32aL0uyPdikvr0awq53hVU58='",
            ),
            (
                "__INCOMPLETE_CHUNKS=[];",
                "'sha256-PEoA+SZ6ZbFCusLsUEMftpXvTp6Abhw9kvgQnCC8l3U='",
            ),
        ] {
            let hash = format!(
                "'sha256-{}'",
                BASE64_STANDARD.encode(Sha256::digest(script.as_bytes()))
            );
            assert_eq!(hash, expected);
            assert!(csp.contains(&hash), "{csp}");
        }
    }

    #[test]
    fn successful_logins_do_not_consume_rate_limit_budget() {
        let (_dir, svc, _token) = test_auth();
        for _ in 0..8 {
            assert!(svc.login("owner", "secret-pass").is_ok());
        }
        for _ in 0..MAX_ATTEMPTS {
            assert!(matches!(
                svc.login("owner", "wrong"),
                Err(AuthError::InvalidCredentials)
            ));
        }
        assert!(matches!(
            svc.login("owner", "secret-pass"),
            Err(AuthError::RateLimited)
        ));
    }
}
