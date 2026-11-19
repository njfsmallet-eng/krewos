//! The production router serves the KrewOS Orrery favicon the shell links to.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::meridian::{FAVICON_PATH, FAVICON_SVG};
use leptos::config::get_configuration;
use tower::ServiceExt;

fn app() -> axum::Router {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()))
}

#[tokio::test]
async fn app_router_serves_the_favicon_as_cacheable_svg() {
    let response = app()
        .oneshot(
            Request::get(FAVICON_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers.get(header::CONTENT_TYPE).map(|v| v.as_bytes()),
        Some(&b"image/svg+xml"[..])
    );
    assert!(
        headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("max-age")),
        "the favicon is cacheable"
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], FAVICON_SVG.as_bytes());
}

#[tokio::test]
async fn the_shell_links_the_favicon() {
    let response = app()
        .oneshot(Request::get("/").body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8_lossy(&body);
    assert!(
        html.contains(&format!(
            "<link rel=\"icon\" href=\"{FAVICON_PATH}\" type=\"image/svg+xml\""
        )),
        "{html}"
    );
}
