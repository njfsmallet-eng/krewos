//! Integration: production `app_router` serves shell HTML with progressive enhancement markers.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::shell_progressive::{SHELL_PROGRESSIVE_SCRIPT_ID, SHELL_PROGRESSIVE_SCRIPT_PATH};
use leptos::config::get_configuration;
use tower::ServiceExt;

#[tokio::test]
async fn get_root_html_includes_shell_progressive_script() {
    let conf = get_configuration(None).expect("leptos configuration");
    let bus = RuntimeEventBus::new();
    let state = RuntimeApiState::new(bus);
    let app = app_router(conf.leptos_options, state);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");

    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8_lossy(&body);
    assert!(
        html.contains(&format!("id=\"{SHELL_PROGRESSIVE_SCRIPT_ID}\""))
            && html.contains(&format!("src=\"{SHELL_PROGRESSIVE_SCRIPT_PATH}\"")),
        "GET / must link progressive shell script (no WASM hydrate), got:\n{html}"
    );
    assert!(
        html.contains("data-agent-create-form"),
        "GET / must mark agent create form for progressive handler, got:\n{html}"
    );
    assert!(
        html.contains("data-cosmos") && html.contains("data-genesis"),
        "GET / must render the cosmos with its genesis ritual, got:\n{html}"
    );
    assert!(
        !html.contains("data-settings-byok") && !html.contains("data-sidebar-routines"),
        "GET / must not mount settings or routines config UI, got:\n{html}"
    );
    assert!(
        html.contains("method=\"post\""),
        "GET / create form must not rely on default GET submit, got:\n{html}"
    );

    let js_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(SHELL_PROGRESSIVE_SCRIPT_PATH)
                .body(Body::empty())
                .expect("js request"),
        )
        .await
        .expect("js response");
    assert_eq!(js_response.status(), StatusCode::OK);
    let js_body = js_response
        .into_body()
        .collect()
        .await
        .expect("js body")
        .to_bytes();
    assert_eq!(
        js_body.as_ref(),
        krewos_web::shell_progressive::SHELL_PROGRESSIVE_JS.as_bytes(),
        "the script route serves the module bundle verbatim"
    );
    assert!(
        html.contains("data-group-create-form")
            && html.contains("action=\"/ui/circles\"")
            && html.contains("action=\"/ui/agents\""),
        "GET / must expose the no-JS genesis and circle forms, got:\n{html}"
    );
}
