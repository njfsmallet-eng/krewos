//! The production router serves the vendored `@xterm/xterm` modules and CSS as immutable assets.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::terminal::{
    XTERM_CSS, XTERM_CSS_PATH, XTERM_FIT_JS, XTERM_FIT_PATH, XTERM_MODULE_JS, XTERM_MODULE_PATH,
    XTERM_UNICODE11_JS, XTERM_UNICODE11_PATH,
};
use leptos::config::get_configuration;
use tower::ServiceExt;

fn app() -> axum::Router {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()))
}

#[tokio::test]
async fn app_router_serves_vendored_xterm_assets_as_immutable() {
    for (path, source, expected_mime) in [
        (
            XTERM_MODULE_PATH,
            XTERM_MODULE_JS,
            "text/javascript; charset=utf-8",
        ),
        (
            XTERM_FIT_PATH,
            XTERM_FIT_JS,
            "text/javascript; charset=utf-8",
        ),
        (
            XTERM_UNICODE11_PATH,
            XTERM_UNICODE11_JS,
            "text/javascript; charset=utf-8",
        ),
        (XTERM_CSS_PATH, XTERM_CSS, "text/css; charset=utf-8"),
    ] {
        let response = app()
            .oneshot(Request::get(path).body(Body::empty()).expect("request"))
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let header_of = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        assert_eq!(
            header_of(header::CONTENT_TYPE).as_deref(),
            Some(expected_mime),
            "{path}: unexpected Content-Type"
        );
        assert_eq!(
            header_of(header::CACHE_CONTROL).as_deref(),
            Some("public, max-age=31536000, immutable"),
            "{path}: immutable cache header expected"
        );
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        assert_eq!(&body[..], source.as_bytes(), "{path}");
    }
}

#[tokio::test]
async fn shell_head_links_xterm_stylesheet() {
    let response = app()
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = std::str::from_utf8(&body).expect("utf-8 html");
    assert!(
        html.contains(&format!("rel=\"stylesheet\" href=\"{XTERM_CSS_PATH}\"")),
        "shell <head> must link xterm stylesheet:\n{html}"
    );
}
