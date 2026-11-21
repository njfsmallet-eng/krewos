//! The user rule: with every `<script>` removed, the server-rendered page still knows who exists,
//! who is speaking, what was said, which agents are joined by whispers, and what each agent's
//! identity looks like. JavaScript may make those facts move; it may not invent them.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use krewos_events::{AgentState, AgentStatus, MessageDelta, RuntimeEvent, ToolStart};
use krewos_runtime::store::{MessageRole, NewAgentProfile, SqliteStore};
use krewos_runtime::{RuntimeApiState, RuntimeEventBus, app_router};
use krewos_web::persona::PersonaTraits;
use leptos::config::get_configuration;
use serde_json::json;
use std::path::PathBuf;
use tower::ServiceExt;

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-ui-no-js-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn traits(hue: u16, energy: u8, warmth: u8, rigor: u8) -> PersonaTraits {
    serde_json::from_value(
        json!({ "hue": hue, "energy": energy, "warmth": warmth, "rigor": rigor }),
    )
    .expect("traits")
}

struct Seeded {
    state: RuntimeApiState,
    circle_id: String,
}

const AGENTS: [(&str, &str, &str); 3] = [
    ("Nova", "Cartographer", "Maps unknown codebases."),
    ("Rook", "Sentinel", "Guards every deploy."),
    ("Iris", "Archivist", "Keeps every thread."),
];

/// Three persona agents, a circle with a transcript and two whispers, and a DM with Nova.
fn seeded(label: &str) -> Seeded {
    let store = SqliteStore::open(temp_db_path(label)).expect("open");
    store.migrate().expect("migrate");
    for (i, (name, title, description)) in AGENTS.iter().enumerate() {
        store
            .create_agent_with_profile(
                name,
                NewAgentProfile {
                    title: (*title).into(),
                    description: (*description).into(),
                    traits: Some(traits(40 + 100 * i as u16, 60, 50, 70)),
                },
            )
            .expect("agent");
    }
    let members = vec!["nova".to_string(), "rook".to_string(), "iris".to_string()];
    let (circle, _) = store.create_group_thread(&members).expect("circle");
    store
        .append_message(&circle.id, MessageRole::User, "Who owns the release?")
        .expect("user row");
    store
        .append_group_assistant_message(&circle.id, "nova", "I mapped the release path.")
        .expect("nova row");
    store
        .insert_agent_peer_message(&circle.id, "nova", "rook", "Check the canary first.", false)
        .expect("whisper 1");
    store
        .insert_agent_peer_message(
            &circle.id,
            "rook",
            "iris",
            "Archive the old runbook.",
            false,
        )
        .expect("whisper 2");
    let dm = store.find_or_create_agent_owned_thread("nova").expect("dm");
    store
        .append_message(&dm.id, MessageRole::User, "Hello Nova, private question.")
        .expect("dm row");

    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);
    let registry = state.presence_registry();
    registry.observe(
        &RuntimeEvent::ToolStart(ToolStart {
            call_id: "c1".into(),
            tool_name: "memory_write".into(),
            ..Default::default()
        })
        .with_agent_scope("nova", Some(&circle.id)),
    );
    registry.observe(&RuntimeEvent::MessageDelta(MessageDelta {
        conversation_id: "rook".into(),
        message_id: "draft-rook-1".into(),
        parent_message_id: "u1".into(),
        delta: "Half a sent".into(),
        thread_id: Some(circle.id.clone()),
    }));
    registry.observe(
        &RuntimeEvent::AgentStatus(AgentStatus {
            state: AgentState::Dreaming,
            ..Default::default()
        })
        .with_agent_scope("iris", None),
    );
    Seeded {
        state,
        circle_id: circle.id,
    }
}

async fn get_html(state: &RuntimeApiState, uri: &str) -> String {
    let conf = get_configuration(None).expect("leptos configuration");
    let app = app_router(conf.leptos_options, state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK, "GET {uri}");
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

/// Remove every `<script …>…</script>` block (inline or `src=`).
fn strip_scripts(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<script") {
        out.push_str(&rest[..start]);
        rest = match rest[start..].find("</script>") {
            Some(end) => &rest[start + end + "</script>".len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// The opening tag of the constellation star for `agent_id`, through the end of its `</li>`.
fn star<'a>(html: &'a str, agent_id: &str) -> &'a str {
    let marker = format!("data-agent-id=\"{agent_id}\"");
    let at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("no star for {agent_id} in:\n{html}"));
    let start = html[..at].rfind("<li").expect("star opens with <li");
    let end = html[at..].find("</li>").expect("star closes") + at;
    &html[start..end]
}

#[tokio::test]
async fn circle_view_without_scripts_still_states_every_fact() {
    let seeded = seeded("circle");
    let raw = get_html(&seeded.state, &format!("/?circle={}", seeded.circle_id)).await;
    let html = strip_scripts(&raw);
    assert!(!html.contains("<script"));

    // Who exists and what each identity looks like (the description is not shown by the star).
    for (name, title, description) in AGENTS {
        let id = name.to_lowercase();
        let star = star(&html, &id);
        for text in [name, title] {
            assert!(star.contains(text), "{text} in star {id}:\n{star}");
        }
        assert!(
            !star.contains(description),
            "{description} in star {id}:\n{star}"
        );
        assert!(
            !star.contains("<svg"),
            "constellation star anchor for {id} must not embed a 2D fallback SVG:\n{star}"
        );
        assert!(
            star.contains("class=\"sigil__art\""),
            "3D hitbox anchor for {id}:\n{star}"
        );
        assert!(star.contains(&format!("href=\"/?agent={id}\"")), "{star}");
    }
    assert!(
        html.contains("WebGL2 and JavaScript are required to run KrewOS."),
        "SSR shell must fail closed inside <noscript> when WebGL2/JS is unavailable"
    );

    // Who is doing what, as data; presence is motion-only on the sigil.
    let nova = star(&html, "nova");
    assert!(nova.contains("data-agent-state=\"tool\""), "{nova}");
    assert!(!nova.contains("memory_write"), "{nova}");
    // The tool in use takes its place in the conversation.
    let run_at = html
        .find("<article data-live-agent=\"nova\"")
        .expect("nova's live line");
    let run = &html[run_at..run_at + html[run_at..].find("</article>").expect("end")];
    assert!(run.contains("data-assistant-agent-id=\"nova\""), "{run}");
    assert!(run.contains("memory_write"), "{run}");
    assert!(run.contains("data-live-phase=\"tool\""), "{run}");
    let rook = star(&html, "rook");
    assert!(rook.contains("data-agent-state=\"speaking\""), "{rook}");
    let iris = star(&html, "iris");
    assert!(iris.contains("data-agent-state=\"dreaming\""), "{iris}");

    // What was said, and what is being said right now.
    for body in ["Who owns the release?", "I mapped the release path."] {
        assert!(html.contains(body), "transcript row {body}");
    }
    assert!(
        !html.contains("Hello Nova, private question."),
        "the circle never shows a DM"
    );
    let rook_at = html
        .find("<article data-live-agent=\"rook\"")
        .expect("rook's live line");
    let rook_line = &html[rook_at..rook_at + html[rook_at..].find("</article>").expect("end")];
    assert!(
        rook_line.contains("data-draft"),
        "in-flight draft: {rook_line}"
    );
    assert!(html.contains("Half a sent"));

    // Whispers are readable in the stream, folded into murmurs (no constellation filaments).
    for body in ["Check the canary first.", "Archive the old runbook."] {
        assert!(html.contains(body), "whisper text {body}");
    }
    assert_eq!(html.matches("data-whisper-id=").count(), 2);
    assert!(
        html.contains("<details data-murmur"),
        "whispers fold without script"
    );
}

#[tokio::test]
async fn intimate_view_renders_the_dm_transcript_of_that_agent() {
    let seeded = seeded("intimate");
    let html = strip_scripts(&get_html(&seeded.state, "/?agent=nova").await);
    assert!(html.contains("data-view=\"intimate\""), "{html}");
    assert!(html.contains("Hello Nova, private question."));
    assert!(!html.contains("Who owns the release?"));
    assert!(
        !html.contains("<article data-live-agent=\"nova\""),
        "a tool run in a circle is not shown in the DM"
    );
    let form_at = html.find("class=\"souffle\"").expect("souffle composer");
    let form = &html[form_at..];
    assert!(form.contains("action=\"/ui/turns\"") || html.contains("action=\"/ui/turns\""));
    assert!(form.contains("name=\"agent_id\" value=\"nova\""), "{form}");
}

#[tokio::test]
async fn field_view_lists_every_circle_and_offers_genesis() {
    let seeded = seeded("field");
    let html = strip_scripts(&get_html(&seeded.state, "/").await);
    assert!(html.contains("data-view=\"field\""));
    assert!(html.contains(&format!("href=\"/?circle={}\"", seeded.circle_id)));
    assert!(html.contains("data-genesis"));
    assert!(html.contains("action=\"/ui/agents\""));
    assert!(html.contains("action=\"/ui/circles\""));
}

#[tokio::test]
async fn field_view_streams_no_draft_it_could_not_keep() {
    // The field has no transcript: a draft shown there would vanish once persisted.
    let seeded = seeded("field-drafts");
    let html = strip_scripts(&get_html(&seeded.state, "/").await);
    assert!(html.contains("data-view=\"field\""));
    assert!(
        !html.contains("data-message-id=\"draft-rook-1\""),
        "no in-flight draft in the field"
    );
    assert!(!html.contains("Half a sent"));
}

#[tokio::test]
async fn unknown_view_targets_fall_back_to_the_field() {
    let seeded = seeded("unknown");
    for uri in ["/?agent=ghost", "/?circle=thread-ghost"] {
        let html = get_html(&seeded.state, uri).await;
        assert!(html.contains("data-view=\"field\""), "{uri}");
    }
}

#[tokio::test]
async fn page_without_store_renders_an_empty_field_not_an_error() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let html = get_html(&state, "/").await;
    assert!(html.contains("data-view=\"field\""));
    assert!(html.contains("data-genesis"));
}

#[tokio::test]
async fn page_inlines_the_stylesheet_verbatim() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let html = get_html(&state, "/").await;
    assert!(
        html.contains(krewos_web::styles::APP_CSS),
        "the <style> must carry APP_CSS unescaped"
    );
}

#[tokio::test]
async fn long_circle_and_intimate_threads_bound_bootstrap_and_walk_older_pages_without_js() {
    let store = SqliteStore::open(temp_db_path("bounded-pagination")).expect("open");
    store.migrate().expect("migrate");
    for (i, (name, title, description)) in AGENTS.iter().enumerate() {
        store
            .create_agent_with_profile(
                name,
                NewAgentProfile {
                    title: (*title).into(),
                    description: (*description).into(),
                    traits: Some(traits(40 + 100 * i as u16, 60, 50, 70)),
                },
            )
            .expect("agent");
    }
    let members = vec!["nova".to_string(), "rook".to_string()];
    let (circle, _) = store.create_group_thread(&members).expect("circle");
    let mut circle_ids = Vec::new();
    for i in 1..=55 {
        let msg = store
            .append_message(
                &circle.id,
                MessageRole::User,
                &format!("circle-entry-{i:03}"),
            )
            .expect("circle msg");
        circle_ids.push(msg.id);
    }

    let dm = store.find_or_create_agent_owned_thread("nova").expect("dm");
    let mut dm_ids = Vec::new();
    for i in 1..=55 {
        let msg = store
            .append_message(&dm.id, MessageRole::User, &format!("dm-entry-{i:03}"))
            .expect("dm msg");
        dm_ids.push(msg.id);
    }

    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);

    // 1. Circle view bounds initial SSR to latest 50 rows and exposes ?before=<msg_6> link.
    let circle_html = strip_scripts(&get_html(&state, &format!("/?circle={}", circle.id)).await);
    assert!(circle_html.contains("circle-entry-055"));
    assert!(circle_html.contains("circle-entry-006"));
    assert!(!circle_html.contains("circle-entry-005"));
    let expected_circle_cursor = &circle_ids[5];
    assert!(
        circle_html.contains(&format!("data-before-cursor=\"{expected_circle_cursor}\"")),
        "expected older cursor in circle HTML"
    );

    // Navigating to the older circle page without JS renders entries 001..005 and no further cursor.
    let older_circle_html = strip_scripts(
        &get_html(
            &state,
            &format!("/?circle={}&before={expected_circle_cursor}", circle.id),
        )
        .await,
    );
    assert!(older_circle_html.contains("circle-entry-001"));
    assert!(older_circle_html.contains("circle-entry-005"));
    assert!(!older_circle_html.contains("circle-entry-006"));
    assert!(!older_circle_html.contains("data-stream-older"));

    // 2. Intimate (1:1 DM) view bounds initial SSR to latest 50 rows and exposes ?before=<msg_6> link.
    let dm_html = strip_scripts(&get_html(&state, "/?agent=nova").await);
    assert!(dm_html.contains("dm-entry-055"));
    assert!(dm_html.contains("dm-entry-006"));
    assert!(!dm_html.contains("dm-entry-005"));
    let expected_dm_cursor = &dm_ids[5];
    assert!(
        dm_html.contains(&format!("data-before-cursor=\"{expected_dm_cursor}\"")),
        "expected older cursor in intimate HTML"
    );

    // Navigating via /ui/stream fragment endpoint with ?agent=nova&before=... returns older rows.
    let older_dm_fragment = strip_scripts(
        &get_html(
            &state,
            &format!("/ui/stream?agent=nova&before={expected_dm_cursor}"),
        )
        .await,
    );
    assert!(older_dm_fragment.contains("dm-entry-001"));
    assert!(older_dm_fragment.contains("dm-entry-005"));
    assert!(!older_dm_fragment.contains("dm-entry-006"));
    assert!(!older_dm_fragment.contains("data-stream-older"));
}
