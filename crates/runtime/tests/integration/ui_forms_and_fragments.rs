//! No-JS forms (post / redirect / get) and the HTML fragments the script swaps in.
//!
//! Forms answer `303 See Other` back to a view; failures come back as `?error=<code>` and render
//! as an alert. Fragments are rendered by the same functions as the page, so each one is
//! byte-identical to its region of `GET /`.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use krewos_runtime::store::{MessageRole, SqliteStore};
use krewos_runtime::{ByokCredentials, RuntimeApiState, RuntimeEventBus, app_router};
use leptos::config::get_configuration;
use std::path::PathBuf;
use tower::ServiceExt;

fn temp_db_path(label: &str) -> PathBuf {
    let dir =
        crate::test_temp_dir().join(format!("krewos-ui-forms-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("store.sqlite")
}

fn store(label: &str) -> SqliteStore {
    let store = SqliteStore::open(temp_db_path(label)).expect("open");
    store.migrate().expect("migrate");
    store
}

fn app(state: &RuntimeApiState) -> axum::Router {
    let conf = get_configuration(None).expect("leptos configuration");
    app_router(conf.leptos_options, state.clone())
}

struct Reply {
    status: StatusCode,
    location: Option<String>,
    content_type: Option<String>,
    body: String,
}

async fn send(state: &RuntimeApiState, method: &str, uri: &str, form: Option<&str>) -> Reply {
    let mut request = Request::builder().method(method).uri(uri);
    if form.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let request = request
        .body(form.map_or_else(Body::empty, |f| Body::from(f.to_string())))
        .expect("request");
    let response = app(state).oneshot(request).await.expect("response");
    let header_text = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let location = header_text(header::LOCATION);
    let content_type = header_text(header::CONTENT_TYPE);
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    Reply {
        status,
        location,
        content_type,
        body: String::from_utf8(bytes.to_vec()).expect("utf-8"),
    }
}

fn assert_redirect(reply: &Reply, location: &str) {
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "body: {}", reply.body);
    assert_eq!(reply.location.as_deref(), Some(location));
}

#[tokio::test]
async fn genesis_form_creates_the_agent_and_lands_on_it() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("genesis"));
    let reply = send(
        &state,
        "POST",
        "/ui/agents",
        Some("name=Nova&title=Cartographer&description=Maps+unknown+codebases.&hue=210&energy=80&warmth=35&rigor=90"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova");

    let page = send(&state, "GET", "/?agent=nova", None).await.body;
    assert!(page.contains("data-view=\"intimate\""));
    assert!(page.contains("Cartographer"), "the star shows the title");
    let roster = send(&state, "GET", "/api/agents", None).await.body;
    assert!(
        roster.contains("\"description\":\"Maps unknown codebases.\""),
        "the description is kept even though the star does not show it: {roster}"
    );
    assert!(
        page.contains("--sigil-hue:210;--sigil-energy:0.80"),
        "{page}"
    );
}

#[tokio::test]
async fn genesis_without_dials_derives_the_persona_from_the_name() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("derived"));
    let reply = send(&state, "POST", "/ui/agents", Some("name=Rook")).await;
    assert_redirect(&reply, "/?agent=rook");
}

#[tokio::test]
async fn invalid_genesis_redirects_with_an_alert_and_writes_nothing() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("invalid"));
    for form in [
        "name=Nova&hue=360",
        "name=Nova&rigor=abc",
        "name=Nova&hue=10",
        "name=",
        &format!("name=Nova&title={}", "t".repeat(81)),
    ] {
        let reply = send(&state, "POST", "/ui/agents", Some(form)).await;
        assert_redirect(&reply, "/?error=agent-rejected");
    }
    let page = send(&state, "GET", "/?error=agent-rejected", None)
        .await
        .body;
    assert!(page.contains("role=\"alert\""), "{page}");
    assert!(page.contains("data-ui-notice=\"agent-rejected\""));
    assert!(
        !page.contains("data-agent-id=\"nova\""),
        "nothing was written"
    );
}

#[tokio::test]
async fn unknown_error_codes_render_no_alert() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("unknown-code"));
    let page = send(&state, "GET", "/?error=%3Cb%3Ehi", None).await.body;
    assert!(!page.contains("data-ui-notice"));
    assert!(!page.contains("<b>hi"));
}

#[tokio::test]
async fn dm_souffle_form_runs_the_turn_and_shows_the_reply() {
    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "sk-test-ui-forms"),
    )
    .with_attached_sqlite_store(store("dm"))
    .with_ingress_stub_sequential_replies(vec!["The map is ready.".into()]);
    {
        let store = state.sqlite_store().expect("store");
        store
            .lock()
            .expect("lock")
            .create_agent("Nova")
            .expect("agent");
    }
    let reply = send(
        &state,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=Draw+the+map"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova");
    let page = send(&state, "GET", "/?agent=nova", None).await.body;
    assert!(page.contains("Draw the map"), "{page}");
    assert!(page.contains("The map is ready."), "{page}");
}

#[tokio::test]
async fn rejected_turn_redirects_back_to_the_view_with_an_alert() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("bad-turn"));
    {
        let store = state.sqlite_store().expect("store");
        store
            .lock()
            .expect("lock")
            .create_agent("Nova")
            .expect("agent");
    }
    let reply = send(&state, "POST", "/ui/turns", Some("agent_id=nova&message=")).await;
    assert_redirect(&reply, "/?agent=nova&error=turn-rejected");
    let reply = send(&state, "POST", "/ui/turns", Some("message=hello")).await;
    assert_redirect(&reply, "/?error=turn-rejected");
}

#[tokio::test]
async fn turn_without_an_api_key_redirects_with_the_missing_key_alert() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("no-byok"));
    {
        let store = state.sqlite_store().expect("store");
        store
            .lock()
            .expect("lock")
            .create_agent("Nova")
            .expect("agent");
    }
    let reply = send(
        &state,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=hello"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova&error=missing-byok");
    let page = send(&state, "GET", "/?agent=nova&error=missing-byok", None)
        .await
        .body;
    assert!(page.contains("KREWOS_LLM_API_KEY"), "{page}");
    assert!(!page.contains("memory is unavailable"), "{page}");
}

#[tokio::test]
async fn circle_form_creates_the_circle_and_lands_on_it() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("circle"));
    {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("lock");
        store.create_agent("Nova").expect("nova");
        store.create_agent("Rook").expect("rook");
        store.create_agent("Iris").expect("iris");
    }
    let reply = send(
        &state,
        "POST",
        "/ui/circles",
        Some("title=+First+Ring+&members=nova&members=rook"),
    )
    .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER);
    let location = reply.location.expect("location");
    assert!(location.starts_with("/?circle="), "{location}");
    let thread_id = location.trim_start_matches("/?circle=").to_string();
    {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("lock");
        let created = store.get_thread(&thread_id).expect("created thread");
        assert_eq!(created.title, "First Ring");
    }
    let page = send(&state, "GET", &location, None).await.body;
    assert!(page.contains("data-view=\"circle\""));
    assert!(page.contains("data-inscription=\"First Ring\""));

    let edit_reply = send(
        &state,
        "POST",
        "/ui/circles",
        Some(&format!(
            "thread_id={thread_id}&title=Orbit+Trio&members=nova&members=iris"
        )),
    )
    .await;
    assert_redirect(&edit_reply, &format!("/?circle={thread_id}"));
    {
        let store = state.sqlite_store().expect("store");
        let store = store.lock().expect("lock");
        let updated = store.get_thread(&thread_id).expect("updated thread");
        assert_eq!(updated.title, "Orbit Trio");
        assert_eq!(
            store.list_thread_members(&thread_id).expect("members"),
            vec!["nova".to_string(), "iris".to_string()]
        );
    }

    let bad_edit = send(
        &state,
        "POST",
        "/ui/circles",
        Some(&format!("thread_id={thread_id}&members=nova")),
    )
    .await;
    assert_redirect(
        &bad_edit,
        &format!("/?circle={thread_id}&error=circle-rejected"),
    );

    let reply = send(&state, "POST", "/ui/circles", Some("members=nova")).await;
    assert_redirect(&reply, "/?error=circle-rejected");
}

#[tokio::test]
async fn forms_without_a_store_redirect_with_store_unavailable() {
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    for (path, form) in [
        ("/ui/agents", "name=Nova"),
        ("/ui/circles", "members=a&members=b"),
    ] {
        let reply = send(&state, "POST", path, Some(form)).await;
        assert_redirect(&reply, "/?error=store-unavailable");
    }
}

/// The body between the first `open` marker and the end of the page region it opens.
fn region<'a>(page: &'a str, fragment: &str) -> &'a str {
    let at = page
        .find(fragment)
        .unwrap_or_else(|| panic!("fragment not found verbatim in page:\n{fragment}\n---\n{page}"));
    &page[at..at + fragment.len()]
}

fn seeded_circle_state(label: &str) -> (RuntimeApiState, String) {
    let store = store(label);
    store.create_agent("Nova").expect("nova");
    store.create_agent("Rook").expect("rook");
    let (circle, _) = store
        .create_group_thread(&["nova".to_string(), "rook".to_string()])
        .expect("circle");
    store
        .append_message(&circle.id, MessageRole::User, "Status?")
        .expect("row");
    store
        .insert_agent_peer_message(&circle.id, "nova", "rook", "Psst.", false)
        .expect("whisper");
    (
        RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store),
        circle.id,
    )
}

#[tokio::test]
async fn fragments_equal_their_region_of_the_full_page() {
    let (state, circle) = seeded_circle_state("fragments");
    let query = format!("?circle={circle}");
    let page = send(&state, "GET", &format!("/{query}"), None).await.body;
    for (path, marker) in [
        ("/ui/constellation", "data-constellation"),
        ("/ui/stream", "Status?"),
        ("/ui/stream", "Psst."),
        ("/ui/cosmos", "data-cosmos"),
    ] {
        let reply = send(&state, "GET", &format!("{path}{query}"), None).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        assert_eq!(
            reply.content_type.as_deref(),
            Some("text/html; charset=utf-8"),
            "{path}"
        );
        assert!(reply.body.contains(marker), "{path}: {}", reply.body);
        region(&page, &reply.body);
    }
}

#[tokio::test]
async fn fragment_status_codes() {
    let (state, _) = seeded_circle_state("fragment-status");
    assert_eq!(
        send(&state, "GET", "/ui/whispers?circle=thread-ghost", None)
            .await
            .status,
        StatusCode::NOT_FOUND,
        "whispers are part of /ui/stream; there is no whisper fragment"
    );
    assert_eq!(
        send(&state, "GET", "/ui/stream?agent=ghost", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&state, "GET", "/ui/sigil?name=Nova&rigor=90", None)
            .await
            .status,
        StatusCode::NOT_FOUND,
        "2D SVG sigil preview endpoint is removed; WebGL2 is required"
    );
    let no_store = RuntimeApiState::new(RuntimeEventBus::new());
    for path in ["/ui/constellation", "/ui/stream"] {
        assert_eq!(
            send(&no_store, "GET", path, None).await.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path}"
        );
    }
}

#[tokio::test]
async fn cosmos_fragment_carries_the_notice_of_its_query() {
    let (state, circle) = seeded_circle_state("cosmos-notice");
    let reply = send(
        &state,
        "GET",
        &format!("/ui/cosmos?circle={circle}&error=turn-rejected"),
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.body.starts_with("<main"), "{}", reply.body);
    assert!(reply.body.contains("data-ui-notice=\"turn-rejected\""));
    assert_eq!(
        send(&state, "GET", "/ui/cosmos?agent=ghost", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn skill_command_in_the_souffle_runs_the_turn_with_that_skill() {
    let workspace =
        crate::test_temp_dir().join(format!("krewos-ui-skill-workspace-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&workspace);
    let skill_dir = workspace.join("nova/.agents/skills/env-setup");
    std::fs::create_dir_all(&skill_dir).expect("skill dir");
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: env-setup\ndescription: Prepare local environment\n---\nCheck rustc and cargo.\n",
    )
    .expect("write SKILL.md");

    let state = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "sk-test-ui-skill"),
    )
    .with_attached_sqlite_store(store("skill"))
    .with_workspace_root(&workspace)
    .with_ingress_stub_sequential_replies(vec![
        "Tooling ready.".into(),
        "Standalone ready.".into(),
    ]);
    {
        let store = state.sqlite_store().expect("store");
        store
            .lock()
            .expect("lock")
            .create_agent("Nova")
            .expect("agent");
    }
    let reply = send(
        &state,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=%2Fenv-setup+Prepare+the+repo"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova");
    let page = send(&state, "GET", "/?agent=nova", None).await.body;
    assert!(
        page.contains("/env-setup Prepare the repo"),
        "the /<skill> prefix remains visible in the transcript: {page}"
    );
    assert!(page.contains("Tooling ready."), "{page}");

    let reply = send(
        &state,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=%2Fenv-setup"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova");
    let page = send(&state, "GET", "/?agent=nova", None).await.body;
    assert!(page.contains("Standalone ready."), "{page}");

    let reply = send(
        &state,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=%2Funknown-skill"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova&error=turn-rejected");
    let _ = std::fs::remove_dir_all(&workspace);
}

#[tokio::test]
async fn genesis_duplicate_name_case_insensitive_redirects_with_agent_name_taken() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("dup-case"));
    let reply = send(&state, "POST", "/ui/agents", Some("name=Jack")).await;
    assert_redirect(&reply, "/?agent=jack");

    let reply = send(&state, "POST", "/ui/agents", Some("name=jack")).await;
    assert_redirect(&reply, "/?error=agent-name-taken");

    let page = send(&state, "GET", "/?error=agent-name-taken", None)
        .await
        .body;
    assert!(
        page.contains("data-ui-notice=\"agent-name-taken\""),
        "{page}"
    );
    assert!(
        page.contains("An agent with this name already exists."),
        "{page}"
    );
    assert!(
        !page.contains("The cosmos is full"),
        "duplicate name is not crew full: {page}"
    );
}

#[tokio::test]
async fn genesis_duplicate_name_nfd_elodie_redirects_with_agent_name_taken() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("dup-nfd-elodie"));
    let reply = send(&state, "POST", "/ui/agents", Some("name=%C3%89lodie")).await;
    assert_redirect(&reply, "/?agent=elodie");

    let reply = send(&state, "POST", "/ui/agents", Some("name=E%CC%81lodie")).await;
    assert_redirect(&reply, "/?error=agent-name-taken");

    let page = send(&state, "GET", "/?error=agent-name-taken", None)
        .await
        .body;
    assert!(
        page.contains("data-ui-notice=\"agent-name-taken\""),
        "{page}"
    );
}

#[tokio::test]
async fn genesis_duplicate_name_exact_redirects_with_agent_name_taken() {
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store("dup-exact"));
    let reply = send(&state, "POST", "/ui/agents", Some("name=Jack")).await;
    assert_redirect(&reply, "/?agent=jack");

    let reply = send(&state, "POST", "/ui/agents", Some("name=Jack")).await;
    assert_redirect(&reply, "/?error=agent-name-taken");

    let page = send(&state, "GET", "/?error=agent-name-taken", None)
        .await
        .body;
    assert!(
        page.contains("An agent with this name already exists."),
        "{page}"
    );
}

#[tokio::test]
async fn genesis_into_a_large_crew_is_born() {
    let store = store("crew-unbounded");
    for i in 0..40 {
        store
            .create_agent(&format!("Agent {i}"))
            .expect("the cosmos always has room");
    }
    let state = RuntimeApiState::with_sqlite_store(RuntimeEventBus::new(), store);

    let reply = send(&state, "POST", "/ui/agents", Some("name=Stowaway")).await;
    assert_redirect(&reply, "/?agent=stowaway");

    let page = send(&state, "GET", "/", None).await.body;
    assert!(page.contains("data-agent-id=\"stowaway\""), "{page}");
    assert!(page.contains("data-genesis"), "genesis stays open");
}

#[tokio::test]
async fn retry_form_reruns_failed_turn_and_clears_failure_marker() {
    let state_fail = RuntimeApiState::with_server_byok(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "sk-test-ui-retry"),
    )
    .with_openai_compat_config(
        krewos_runtime::OpenAiCompatConfig::new("http://127.0.0.1:9/v1", "stub-model")
            .with_max_retries(0),
    )
    .with_attached_sqlite_store(store("ui-retry"));
    {
        let store = state_fail.sqlite_store().expect("store");
        store
            .lock()
            .expect("lock")
            .create_agent("Nova")
            .expect("agent");
    }
    let reply = send(
        &state_fail,
        "POST",
        "/ui/turns",
        Some("agent_id=nova&message=Retry+me"),
    )
    .await;
    assert_redirect(&reply, "/?agent=nova&error=turn-rejected");
    let failed_page = send(&state_fail, "GET", "/?agent=nova", None).await.body;
    assert!(failed_page.contains("data-turn-retry"), "{failed_page}");

    let store_arc = state_fail.sqlite_store().expect("store").clone();
    let user_msg_id = {
        let s = store_arc.lock().expect("lock");
        let thread = s.agent_dm_thread("nova").expect("find").expect("thread");
        let msgs = s.list_messages_for_thread(&thread.id).expect("msgs");
        assert_eq!(msgs.len(), 1);
        msgs[0].id.clone()
    };

    let state_ok = RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "sk-test-ui-retry"),
    )
    .with_attached_sqlite_store_arc(store_arc)
    .with_ingress_stub_sequential_replies(vec!["Recovered on UI retry.".into()]);

    let retry_reply = send(
        &state_ok,
        "POST",
        "/ui/turns/retry",
        Some(&format!("turn_id={user_msg_id}&agent_id=nova")),
    )
    .await;
    assert_redirect(&retry_reply, "/?agent=nova");
    let recovered_page = send(&state_ok, "GET", "/?agent=nova", None).await.body;
    assert!(recovered_page.contains("Retry me"), "{recovered_page}");
    assert!(
        recovered_page.contains("Recovered on UI retry."),
        "{recovered_page}"
    );
    assert!(
        !recovered_page.contains("data-turn-retry"),
        "{recovered_page}"
    );
}

#[tokio::test]
async fn ui_plan_fragment_renders_active_working_plan_scrubs_secrets_and_hides_when_cleared() {
    let db = store("ui-plan-dock");
    let agent = db.create_agent("Nova").expect("agent");
    let thread = db.create_thread(&agent.id).expect("thread");
    let secret = "krewos-ui-plan-secret-887766";
    let vault_key = krewos_runtime::vault::VaultKey::from_env();
    let scope = krewos_runtime::vault::VaultScope::Agent(agent.id.clone());
    let ciphertext = vault_key
        .encrypt(&scope, "PLAN_TOKEN", secret)
        .expect("encrypt vault secret");
    db.upsert_vault_secret(
        &scope,
        "PLAN_TOKEN",
        "Plan Token",
        None,
        None,
        &ciphertext,
        None,
    )
    .expect("seed vault secret");

    let state = RuntimeApiState::new(RuntimeEventBus::new()).with_attached_sqlite_store(db);

    // Initially no active working plan: /ui/plan renders hidden empty dock.
    let empty_reply = send(&state, "GET", &format!("/ui/plan?agent={}", agent.id), None).await;
    assert_eq!(empty_reply.status, StatusCode::OK);
    assert!(empty_reply.body.contains("data-working-plan-dock"));
    assert!(empty_reply.body.contains("hidden"));
    assert!(!empty_reply.body.contains("data-working-plan-card"));

    // Persist an active working plan containing a Vault secret, plus internal verified facts
    // that must remain strictly runtime-internal and never render in the UX.
    {
        let store_arc = state.sqlite_store().expect("store");
        let guard = store_arc.lock().expect("lock");
        guard
            .record_tool_archive(&krewos_runtime::store::NewToolArchive {
                call_id: "call-probe-1".into(),
                thread_id: thread.id.clone(),
                agent_id: agent.id.clone(),
                turn_id: None,
                audit_seq: Some(1),
                tool_name: "shell_exec".into(),
                cmd_digest: None,
                is_mutating: false,
                ok: true,
                exit_code: Some(0),
                timed_out: false,
                raw_output: "kubecost".into(),
                truncated: false,
            })
            .expect("seed tool archive");
        guard
            .apply_verified_fact_mutations(
                &thread.id,
                &agent.id,
                &[krewos_runtime::store::VerifiedFactInput {
                    fact_key: "kubecost.namespace".into(),
                    fact_value: "kubecost".into(),
                    step_id: Some("s1".into()),
                    source_call_id: "call-probe-1".into(),
                }],
                &[],
            )
            .expect("seed verified fact");
        guard
            .upsert_working_plan(&krewos_runtime::WorkingPlan {
                thread_id: thread.id.clone(),
                agent_id: agent.id.clone(),
                objective: format!("Deploy service with {secret}"),
                constraints: vec!["ANCHOR-UI-9001".into()],
                steps: vec![
                    krewos_runtime::PlanStep {
                        id: "s1".into(),
                        title: "Prepare schema".into(),
                        status: krewos_runtime::PlanStepStatus::Done,
                        note: Some("Migration v13 ready".into()),
                    },
                    krewos_runtime::PlanStep {
                        id: "s2".into(),
                        title: "Verify live UI".into(),
                        status: krewos_runtime::PlanStepStatus::InProgress,
                        note: None,
                    },
                ],
                notes: format!("Do not leak {secret}"),
                updated_at: String::new(),
            })
            .expect("upsert working plan");
    }

    let active_reply = send(&state, "GET", &format!("/ui/plan?agent={}", agent.id), None).await;
    assert_eq!(active_reply.status, StatusCode::OK);
    assert!(
        active_reply.body.contains("data-working-plan-card"),
        "{}",
        active_reply.body
    );
    assert!(
        active_reply.body.contains(">1/2<"),
        "expected progress count 1/2: {}",
        active_reply.body
    );
    assert!(active_reply.body.contains("Verify live UI"));
    assert!(active_reply.body.contains("ANCHOR-UI-9001"));
    assert!(
        !active_reply.body.contains("kubecost.namespace")
            && !active_reply.body.contains("1 verified")
            && !active_reply.body.contains("data-plan-facts"),
        "internal verified facts must not be rendered in /ui/plan: {}",
        active_reply.body
    );
    assert!(
        !active_reply.body.contains(secret),
        "Vault secret must never appear in /ui/plan HTML: {}",
        active_reply.body
    );

    // Full SSR page GET /?agent=<id> includes the exact same working plan dock inside souffle.
    let full_page = send(&state, "GET", &format!("/?agent={}", agent.id), None).await;
    assert_eq!(full_page.status, StatusCode::OK);
    assert!(full_page.body.contains("data-ui-plan-path=\"/ui/plan\""));
    assert!(full_page.body.contains("data-working-plan-card"));
    assert!(!full_page.body.contains("kubecost.namespace"));
    assert!(!full_page.body.contains(secret));

    // Clear the plan while verified facts remain in SQLite: /ui/plan must return hidden dock
    // rather than rendering a phantom "Verified state" card.
    {
        let store_arc = state.sqlite_store().expect("store");
        let guard = store_arc.lock().expect("lock");
        assert!(
            guard
                .delete_working_plan(&thread.id, &agent.id)
                .expect("delete")
        );
        assert_eq!(
            guard
                .list_verified_facts(&thread.id, &agent.id)
                .expect("facts remain")
                .len(),
            1
        );
    }
    let cleared_reply = send(&state, "GET", &format!("/ui/plan?agent={}", agent.id), None).await;
    assert_eq!(cleared_reply.status, StatusCode::OK);
    assert!(
        cleared_reply.body.contains("hidden"),
        "plan dock must hide when plan is cleared even if verified facts remain: {}",
        cleared_reply.body
    );
    assert!(!cleared_reply.body.contains("data-working-plan-card"));
    assert!(!cleared_reply.body.contains("Verified state"));
}

#[tokio::test]
async fn api_browser_navigate_enforces_ssrf_guard_and_accepts_local_dev_ports() {
    let db = store("api-browser-nav");
    let agent = db.create_agent("Navigator").expect("agent");
    let state = RuntimeApiState::new(RuntimeEventBus::new()).with_attached_sqlite_store(db);
    let router = app(&state);

    let post_nav = |url: &str| {
        let router = router.clone();
        let uri = format!("/api/agents/{}/browser/navigate", agent.id);
        let payload = serde_json::json!({ "url": url }).to_string();
        async move {
            let resp = router
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(payload))
                        .expect("request"),
                )
                .await
                .expect("oneshot");
            let status = resp.status();
            let bytes = resp.into_body().collect().await.expect("body").to_bytes();
            let body = String::from_utf8_lossy(&bytes).into_owned();
            (status, body)
        }
    };

    // 1. Non-HTTP(S) scheme rejected with 400
    let (st_bad, body_bad) = post_nav("javascript:alert(1)").await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST, "{body_bad}");
    assert!(body_bad.contains("invalid_browser_url"), "{body_bad}");

    // 2. Reserved internal ports & metadata rejected with 403
    for blocked in [
        "http://127.0.0.1:3000/api/vault",
        "http://localhost:8080/ca.crt",
        "https://localhost:8443/",
        "http://127.0.0.1:8931/mcp",
        "http://169.254.169.254:8000/",
        "http://krewos.localhost:8000/",
    ] {
        let (st, body) = post_nav(blocked).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{blocked} -> {body}");
        assert!(
            body.contains("forbidden_browser_url"),
            "{blocked} -> {body}"
        );
    }

    // 3. Valid local dev port passes SSRF guard (returns 503 browser_unavailable without sidecar)
    let (st_dev, body_dev) = post_nav("http://localhost:8000/").await;
    assert_eq!(st_dev, StatusCode::SERVICE_UNAVAILABLE, "{body_dev}");
    assert!(body_dev.contains("browser_unavailable"), "{body_dev}");
}
