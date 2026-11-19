//! The production router serves the bundled text font and the shell preloads it.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::meridian::{MONO_FONT_PATH, MONO_FONT_TTF, TEXT_FONT_PATH, TEXT_FONT_TTF};
use leptos::config::get_configuration;
use tower::ServiceExt;

fn app() -> axum::Router {
    let leptos_options = get_configuration(None)
        .expect("leptos configuration")
        .leptos_options;
    app_router(leptos_options, RuntimeApiState::new(RuntimeEventBus::new()))
}

#[tokio::test]
async fn app_router_serves_the_text_font_as_cacheable_truetype() {
    let response = app()
        .oneshot(
            Request::get(TEXT_FONT_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.as_bytes()),
        Some(&b"font/ttf"[..])
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], TEXT_FONT_TTF);
}

#[tokio::test]
async fn app_router_serves_the_mono_font_as_cacheable_truetype() {
    let response = app()
        .oneshot(
            Request::get(MONO_FONT_PATH)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.as_bytes()),
        Some(&b"font/ttf"[..])
    );
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(&body[..], MONO_FONT_TTF);
}

#[tokio::test]
async fn the_shell_preloads_the_text_font() {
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
            "<link rel=\"preload\" href=\"{TEXT_FONT_PATH}\" as=\"font\" type=\"font/ttf\" crossorigin"
        )),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<link rel=\"preload\" href=\"{MONO_FONT_PATH}\" as=\"font\" type=\"font/ttf\" crossorigin"
        )),
        "{html}"
    );
}
