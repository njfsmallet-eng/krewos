//! The production router serves the vendored Three.js build as immutable JavaScript modules.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::orrery::{THREE_CORE_JS, THREE_CORE_PATH, THREE_MODULE_JS, THREE_MODULE_PATH};
use leptos::config::get_configuration;
use tower::ServiceExt;

fn app() -> axum::Router {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()))
}

#[tokio::test]
async fn app_router_serves_both_three_modules_for_ever() {
    for (path, source) in [
        (THREE_MODULE_PATH, THREE_MODULE_JS),
        (THREE_CORE_PATH, THREE_CORE_JS),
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
            Some("text/javascript; charset=utf-8"),
            "{path}: module scripts need a JavaScript MIME type"
        );
        assert_eq!(
            header_of(header::CACHE_CONTROL).as_deref(),
            Some("public, max-age=31536000, immutable"),
            "{path}: the path carries the version"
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
async fn shell_head_preloads_three_js_modules_to_avoid_waterfall_on_boot() {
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
        html.contains(&format!(
            "rel=\"modulepreload\" href=\"{THREE_MODULE_PATH}\""
        )) && html.contains(&format!("rel=\"modulepreload\" href=\"{THREE_CORE_PATH}\"")),
        "shell <head> must modulepreload Three.js entry and core so 3D cosmos boots without a sequential fetch waterfall:\n{html}"
    );
}
