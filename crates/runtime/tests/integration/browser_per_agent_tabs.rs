//! Per-agent dedicated browser tab orchestration on the shared `@playwright/mcp` server.
//!
//! Requirements verified:
//! 1. `browser_tabs` is kept as an internal runtime primitive and never offered to the LLM
//!    (`list_tools`, `openai_tools_wire`, `has_tool` exclude it; model calls to `browser_tabs`
//!    are refused with `tool_not_offered`).
//! 2. In a multi-agent conversation, the first agent reuses the initial `about:blank` tab (0)
//!    while the second agent gets a newly created tab (1). When the first agent acts again,
//!    the runtime automatically selects tab 0 before executing its `browser_*` tool call,
//!    and strips `### Open tabs` from the model-facing output.
//! 3. Internal `browser_tabs` housekeeping calls never emit `tool.start` / `tool.end` SSE events
//!    and never consume the turn's `max_tool_calls` budget.
//! 4. If an agent's `browser_click` opens a popup (`target="_blank"`), the runtime closes the
//!    agent's old tab, adopts and selects the newly opened popup tab, shifts subsequent agent tab
//!    indices accordingly, and returns the snapshot of the new popup tab.
//! 5. Deleting an agent (`DELETE /api/agents/{id}`) closes its dedicated browser tab while leaving
//!    other agents' tabs and user manual tabs untouched.

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures::StreamExt;
use krewos_events::RuntimeEvent;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    Gateway, McpClientSettings, McpServerEndpoint, McpTransportClient, ResolvedMcpServer,
    RuntimeApiState, RuntimeEventBus, ToolCallRequest, ToolLoopMax,
    agent_loop::{
        ByokCredentials, OneTurnLlmBackend, OneTurnOutcome, OneTurnRequest, StubByokProvider,
        shared_mcp_tool_gateway,
    },
    compile_turn_messages,
    group_turn_post_helpers::post_group_turn_and_flush,
    run_one_turn,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SimTab {
    title: String,
    url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedRpc {
    tool_name: String,
    arguments: Value,
    agent_id: String,
    profile_dir: String,
    active_tab_before: usize,
    active_url_before: String,
    workspace_existed_on_rpc_entry: bool,
}

#[derive(Debug, Clone)]
struct AgentProfileSimState {
    profile_dir: String,
    tabs: Vec<SimTab>,
    current: usize,
    saved_passwords: HashMap<String, String>,
    reset_count: usize,
}

impl Default for AgentProfileSimState {
    fn default() -> Self {
        Self {
            profile_dir: String::new(),
            tabs: vec![SimTab {
                title: String::new(),
                url: "about:blank".into(),
            }],
            current: 0,
            saved_passwords: HashMap::new(),
            reset_count: 0,
        }
    }
}

impl AgentProfileSimState {
    fn render_tabs_markdown(&self) -> String {
        if self.tabs.is_empty() {
            return "No open tabs. Navigate to a URL to create one.".into();
        }
        let mut lines = Vec::with_capacity(self.tabs.len());
        for (i, tab) in self.tabs.iter().enumerate() {
            let current = if i == self.current { " (current)" } else { "" };
            lines.push(format!("- {i}:{current} [{}]({})", tab.title, tab.url));
        }
        lines.join("\n")
    }

    fn render_page_response(&self, action_code: &str, snapshot_body: &str) -> String {
        let mut sections = Vec::new();
        if !action_code.is_empty() {
            sections.push(format!(
                "### Ran Playwright code\n```js\n{action_code}\n```"
            ));
        }
        if self.tabs.len() != 1 {
            sections.push(format!("### Open tabs\n{}", self.render_tabs_markdown()));
        }
        if let Some(tab) = self.tabs.get(self.current) {
            sections.push(format!(
                "### Page\n- Page URL: {}\n- Page Title: {}",
                tab.url, tab.title
            ));
        }
        sections.push(format!("### Snapshot\n```yaml\n{snapshot_body}\n```"));
        sections.join("\n")
    }
}

#[derive(Debug, Default)]
struct BrowserSimState {
    profiles: HashMap<String, AgentProfileSimState>,
    purged_agents: Vec<String>,
    focused_agent: Option<String>,
    rpc_log: Vec<RecordedRpc>,
    observed_workspace_root: Option<std::path::PathBuf>,
}

impl BrowserSimState {
    fn profile_mut(&mut self, agent_id: &str, profile_dir: &str) -> &mut AgentProfileSimState {
        let key = if agent_id.is_empty() {
            "_default"
        } else {
            agent_id
        };
        let entry = self.profiles.entry(key.to_string()).or_default();
        if !profile_dir.is_empty() {
            entry.profile_dir = profile_dir.to_string();
        }
        entry
    }

    fn agent_tabs(&self, agent_id: &str) -> Vec<SimTab> {
        self.profiles
            .get(agent_id)
            .map(|p| p.tabs.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone)]
struct MockPlaywrightBrowserServer {
    state: Arc<Mutex<BrowserSimState>>,
}

fn object_schema() -> Arc<Map<String, Value>> {
    let Value::Object(map) = json!({ "type": "object", "additionalProperties": true }) else {
        unreachable!("object literal")
    };
    Arc::new(map)
}

fn text_result(text: impl Into<String>) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text.into())]).into()
}

impl ServerHandler for MockPlaywrightBrowserServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = vec![
            Tool::new("browser_tabs", "Manage tabs", object_schema()),
            Tool::new("browser_navigate", "Navigate to URL", object_schema()),
            Tool::new("browser_snapshot", "Page snapshot", object_schema()),
            Tool::new("browser_click", "Click element", object_schema()),
        ];
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let mut st = self.state.lock().expect("sim state lock");
        let args_val = Value::Object(request.arguments.clone().unwrap_or_default());
        let meta = args_val.get("_meta");
        let agent_id = meta
            .and_then(|m| m.get("agent_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let profile_dir = meta
            .and_then(|m| m.get("profile_dir"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let focus = meta
            .and_then(|m| m.get("focus"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let profile_op = meta
            .and_then(|m| m.get("profile_op"))
            .and_then(|v| v.as_str())
            .map(str::to_string);

        if focus && !agent_id.is_empty() {
            st.focused_agent = Some(agent_id.clone());
        }

        let workspace_existed_on_rpc_entry = !agent_id.is_empty()
            && st
                .observed_workspace_root
                .as_ref()
                .is_some_and(|root| root.join(&agent_id).is_dir());

        if profile_op.as_deref() == Some("purge") {
            st.profiles.remove(&agent_id);
            st.purged_agents.push(agent_id.clone());
            st.rpc_log.push(RecordedRpc {
                tool_name: request.name.to_string(),
                arguments: args_val,
                agent_id,
                profile_dir,
                active_tab_before: 0,
                active_url_before: String::new(),
                workspace_existed_on_rpc_entry,
            });
            return Ok(text_result(
                "### Result\nNo open tabs. Navigate to a URL to create one.",
            ));
        }

        if profile_op.as_deref() == Some("reset") {
            let p = st.profile_mut(&agent_id, &profile_dir);
            p.tabs = vec![SimTab {
                title: String::new(),
                url: "about:blank".into(),
            }];
            p.current = 0;
            p.saved_passwords.clear();
            p.reset_count += 1;
        }

        let (active_tab_before, active_url_before) = {
            let p = st.profile_mut(&agent_id, &profile_dir);
            let url = p
                .tabs
                .get(p.current)
                .map(|t| t.url.clone())
                .unwrap_or_default();
            (p.current, url)
        };
        st.rpc_log.push(RecordedRpc {
            tool_name: request.name.to_string(),
            arguments: args_val.clone(),
            agent_id: agent_id.clone(),
            profile_dir: profile_dir.clone(),
            active_tab_before,
            active_url_before,
            workspace_existed_on_rpc_entry,
        });

        let p = st.profile_mut(&agent_id, &profile_dir);
        match request.name.as_ref() {
            "browser_tabs" => {
                let action = args_val
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("list");
                match action {
                    "list" => {
                        if p.tabs.is_empty() {
                            p.tabs.push(SimTab {
                                title: String::new(),
                                url: "about:blank".into(),
                            });
                            p.current = 0;
                        }
                    }
                    "new" => {
                        let url = args_val
                            .get("url")
                            .and_then(|v| v.as_str())
                            .unwrap_or("about:blank")
                            .to_string();
                        p.tabs.push(SimTab {
                            title: format!("Title:{url}"),
                            url,
                        });
                        p.current = p.tabs.len() - 1;
                    }
                    "select" => {
                        let idx = args_val
                            .get("index")
                            .and_then(|v| v.as_u64())
                            .expect("select index") as usize;
                        assert!(idx < p.tabs.len(), "select index {idx} out of bounds");
                        p.current = idx;
                    }
                    "close" => {
                        let idx = args_val
                            .get("index")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize)
                            .unwrap_or(p.current);
                        assert!(idx < p.tabs.len(), "close index {idx} out of bounds");
                        p.tabs.remove(idx);
                        if p.tabs.is_empty() {
                            p.current = 0;
                        } else if p.current >= p.tabs.len() {
                            p.current = p.tabs.len() - 1;
                        } else if idx < p.current {
                            p.current -= 1;
                        }
                    }
                    other => panic!("unexpected browser_tabs action: {other}"),
                }
                Ok(text_result(format!(
                    "### Result\n{}",
                    p.render_tabs_markdown()
                )))
            }
            "browser_navigate" => {
                let url = args_val
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("about:blank")
                    .to_string();
                if let Some(pw) = args_val.get("save_password").and_then(|v| v.as_str()) {
                    p.saved_passwords.insert(url.clone(), pw.to_string());
                }
                let current = p.current;
                if let Some(tab) = p.tabs.get_mut(current) {
                    tab.title = format!("Title:{url}");
                    tab.url = url.clone();
                }
                let pw_note = p
                    .saved_passwords
                    .get(&url)
                    .map(|pw| format!(" (saved_password={pw})"))
                    .unwrap_or_default();
                Ok(text_result(p.render_page_response(
                    &format!("await page.goto('{url}');"),
                    &format!("- document \"DOM of {url}{pw_note}\""),
                )))
            }
            "browser_snapshot" => {
                let url = p
                    .tabs
                    .get(p.current)
                    .map(|t| t.url.clone())
                    .unwrap_or_default();
                let pw_note = p
                    .saved_passwords
                    .get(&url)
                    .map(|pw| format!(" (saved_password={pw})"))
                    .unwrap_or_default();
                Ok(text_result(p.render_page_response(
                    "",
                    &format!("- document \"DOM of {url}{pw_note}\""),
                )))
            }
            "browser_click" => {
                if let Some(popup_url) = args_val.get("opens_popup_url").and_then(|v| v.as_str()) {
                    // Simulate Playwright `_onPageCreated`: appends a new tab at the end WITHOUT
                    // changing `_currentTab`.
                    p.tabs.push(SimTab {
                        title: format!("Title:{popup_url}"),
                        url: popup_url.to_string(),
                    });
                }
                let url = p
                    .tabs
                    .get(p.current)
                    .map(|t| t.url.clone())
                    .unwrap_or_default();
                Ok(text_result(p.render_page_response(
                    "await page.click('a');",
                    &format!("- document \"DOM of {url}\""),
                )))
            }
            other => panic!("unexpected tool call: {other}"),
        }
    }
}

struct RunningBrowserFixture {
    port: u16,
    url: String,
    state: Arc<Mutex<BrowserSimState>>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for RunningBrowserFixture {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn spawn_browser_fixture_on_listener(
    listener: TcpListener,
    state: Arc<Mutex<BrowserSimState>>,
) -> RunningBrowserFixture {
    listener.set_nonblocking(true).expect("set_nonblocking");
    let port = listener.local_addr().expect("local_addr").port();
    let server = MockPlaywrightBrowserServer {
        state: Arc::clone(&state),
    };
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(["localhost".to_string(), "127.0.0.1".to_string()]);
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("fixture runtime");
        rt.block_on(async move {
            let service = StreamableHttpService::new(
                move || Ok(server.clone()),
                Arc::new(LocalSessionManager::default()),
                config,
            );
            let app = axum::Router::new().nest_service("/mcp", service);
            let listener = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
            tokio::select! {
                _ = axum::serve(listener, app) => {}
                _ = shutdown_rx => {}
            }
        });
        rt.shutdown_timeout(Duration::from_millis(50));
    });
    std::thread::sleep(Duration::from_millis(50));
    RunningBrowserFixture {
        port,
        url: format!("http://127.0.0.1:{port}/mcp"),
        state,
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
    }
}

fn spawn_browser_fixture() -> RunningBrowserFixture {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    spawn_browser_fixture_on_listener(listener, Arc::new(Mutex::new(BrowserSimState::default())))
}

impl RunningBrowserFixture {
    /// Simulate `docker compose restart browser`: stop the HTTP MCP server, discard all active
    /// `Mcp-Session-Id` sessions, and start a fresh Chromium + `@playwright/mcp` on the same port.
    fn restart(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let listener = (0..50)
            .find_map(
                |attempt| match TcpListener::bind(("127.0.0.1", self.port)) {
                    Ok(l) => Some(l),
                    Err(_) if attempt < 49 => {
                        std::thread::sleep(Duration::from_millis(20));
                        None
                    }
                    Err(e) => panic!("rebind browser fixture port {}: {e:?}", self.port),
                },
            )
            .expect("rebind browser fixture port");
        *self = spawn_browser_fixture_on_listener(
            listener,
            Arc::new(Mutex::new(BrowserSimState::default())),
        );
    }
}

fn connect_browser_client(fixture: &RunningBrowserFixture) -> Arc<McpTransportClient> {
    let client = McpTransportClient::connect_catalog(
        vec![ResolvedMcpServer {
            approved_tools: Some(vec![
                "browser_navigate".into(),
                "browser_snapshot".into(),
                "browser_click".into(),
            ]),
            name: "browser".into(),
            endpoint: McpServerEndpoint::Remote {
                url: fixture.url.clone(),
                headers: HashMap::new(),
            },
        }],
        McpClientSettings::default(),
    )
    .expect("connect browser MCP fixture");
    Arc::new(client)
}

fn open_migrated_store(label: &str) -> SqliteStore {
    let dir = crate::test_temp_dir().join(format!(
        "krewos-browser-tabs-{label}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open sqlite");
    store.migrate().expect("migrate");
    store
}

#[tokio::test]
async fn browser_tabs_is_hidden_from_model_catalog_and_refused_if_called_directly() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);

    assert!(
        !client.has_tool("browser_tabs"),
        "browser_tabs must not be exposed as a model-callable tool"
    );
    assert!(client.has_tool("browser_navigate"));
    let offered_names: Vec<String> = client.list_tools().into_iter().map(|t| t.name).collect();
    assert!(
        !offered_names.contains(&"browser_tabs".to_string()),
        "list_tools must hide browser_tabs: {offered_names:?}"
    );

    let bus = RuntimeEventBus::new();
    let mut sub = Box::pin(bus.subscribe());
    let mut gateway = Gateway::new();
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "done".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "call-forbidden-tabs".into(),
                tool_name: "browser_tabs".into(),
                arguments: json!({ "action": "close", "index": 0 }),
            }),
            None,
        ],
    );
    let request = OneTurnRequest {
        conversation_id: "morgan".into(),
        parent_message_id: "msg-u1".into(),
        user_text: "try browser_tabs".into(),
        skill_instructions: None,
        compiled_chat_messages: compile_turn_messages(None, None, &[], "try browser_tabs"),
        byok: Some(ByokCredentials::new("stub", "secret")),
        llm: OneTurnLlmBackend::Stub(stub),
        tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
        offer_send_dm_to_user_tool: false,
        offer_send_to_agent_tool: false,
        offer_stay_silent_tool: false,
        dm_persist_store: None,
        group_canal_thread_id: None,
        thread_id: None,
        group_canal_reply_sanitize: None,
        assistant_message_id: None,
        assistant_message_created_at: None,
        tool_loop_max: ToolLoopMax::new(3).unwrap(),
        tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
        test_seams: krewos_runtime::OneTurnTestSeams::default(),
        mcp_openai_tools: client.openai_tools_wire(),
        mcp_tool_result_max_chars: None,
        debug_turn_id: None,
        shell_exec: None,
    };
    let outcome = run_one_turn(&bus, Some(&mut gateway), request).await;
    assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));

    let mut events = Vec::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        events.push(ev);
    }
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            RuntimeEvent::ToolRefused(r) if r.call_id == "call-forbidden-tabs" && r.reason == "tool_not_offered"
        )),
        "direct model call to browser_tabs must be refused as tool_not_offered: {events:?}"
    );
}

#[tokio::test]
async fn two_agents_in_same_circle_each_keep_their_own_dedicated_tab_across_wakes() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);
    let store = open_migrated_store("circle-two-agents");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");
    let (thread, _) = store
        .create_group_thread(&[morgan.id.clone(), jordan.id.clone()])
        .expect("group");
    let canal_id = thread.id.clone();

    // Turn 1: broadcast wakes Morgan (Lead), then Jordan (Specialist).
    // - Morgan navigates to https://alpha.example and posts on the canal.
    // - Jordan navigates to https://beta.example and posts on the canal.
    // - Continuation wake for Morgan: Morgan calls browser_snapshot() to read its page, then stays silent.
    // - Continuation wake for Jordan: stays silent.
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![
            String::new(),
            "J'ai ouvert Alpha.".into(),
            String::new(),
            "J'ai ouvert Beta.".into(),
            String::new(),
            String::new(),
            String::new(),
        ],
        vec![
            Some(ToolCallRequest {
                call_id: "call-morgan-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://alpha.example" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call-jordan-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://beta.example" }),
            }),
            None,
            Some(ToolCallRequest {
                call_id: "call-morgan-snap".into(),
                tool_name: "browser_snapshot".into(),
                arguments: json!({}),
            }),
            None,
            None,
        ],
    )
    .with_prompt_capture();

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "test-secret"),
        store,
    )
    .with_ingress_stub_sequential_provider(stub.clone())
    .with_mcp_transport_client(Some(Arc::clone(&client)));
    let app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state.clone(),
    );
    let mut sub = Box::pin(state.event_bus().subscribe());

    let (status, _) = post_group_turn_and_flush(
        &app,
        &state,
        json!({ "message": "Consultez chacun votre site.", "thread_id": canal_id }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let mut bus_events = Vec::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(Duration::from_millis(100), sub.as_mut().next()).await
    {
        bus_events.push(ev);
    }

    // 1. Both agents have their own isolated browser profile and window (each at tab 0).
    {
        let sim = fixture.state.lock().expect("sim state");
        assert_eq!(
            sim.agent_tabs("morgan"),
            vec![SimTab {
                title: "Title:https://alpha.example".into(),
                url: "https://alpha.example".into(),
            }]
        );
        assert_eq!(
            sim.agent_tabs("jordan"),
            vec![SimTab {
                title: "Title:https://beta.example".into(),
                url: "https://beta.example".into(),
            }]
        );
        // When Morgan called browser_snapshot on continuation wake, Morgan's isolated profile was used!
        let snap_rpc = sim
            .rpc_log
            .iter()
            .find(|r| r.tool_name == "browser_snapshot")
            .expect("morgan browser_snapshot rpc");
        assert_eq!(snap_rpc.agent_id, "morgan");
        assert_eq!(
            snap_rpc.profile_dir,
            "/var/lib/krewos-browser/profiles/morgan"
        );
        assert_eq!(snap_rpc.active_tab_before, 0);
        assert_eq!(snap_rpc.active_url_before, "https://alpha.example");
        assert_eq!(
            snap_rpc.arguments.get("_meta").and_then(|m| m.get("cwd")),
            Some(&json!("/workspace/morgan"))
        );
        let jordan_nav_rpc = sim
            .rpc_log
            .iter()
            .find(|r| {
                r.tool_name == "browser_navigate"
                    && r.arguments.get("url") == Some(&json!("https://beta.example"))
            })
            .expect("jordan browser_navigate rpc");
        assert_eq!(jordan_nav_rpc.agent_id, "jordan");
        assert_eq!(
            jordan_nav_rpc.profile_dir,
            "/var/lib/krewos-browser/profiles/jordan"
        );
        assert_eq!(
            jordan_nav_rpc
                .arguments
                .get("_meta")
                .and_then(|m| m.get("cwd")),
            Some(&json!("/workspace/jordan"))
        );
    }

    // 2. Morgan's prompt after browser_snapshot contains DOM of https://alpha.example (not beta!)
    //    and does NOT leak `### Open tabs`.
    let prompts = stub.captured_prompts();
    let morgan_post_snap_prompt = prompts
        .iter()
        .find(|msgs| {
            msgs.iter()
                .any(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call-morgan-snap"))
        })
        .expect("captured prompt after call-morgan-snap");
    let snap_tool_msg = morgan_post_snap_prompt
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("call-morgan-snap"))
        .expect("tool message for call-morgan-snap");
    assert!(
        snap_tool_msg
            .content
            .contains("DOM of https://alpha.example"),
        "Morgan must see its own tab's DOM: {}",
        snap_tool_msg.content
    );
    assert!(
        !snap_tool_msg.content.contains("https://beta.example"),
        "Morgan must not see Jordan's tab URL: {}",
        snap_tool_msg.content
    );
    assert!(
        !snap_tool_msg.content.contains("### Open tabs"),
        "### Open tabs section must be stripped: {}",
        snap_tool_msg.content
    );

    // 3. No SSE tool.start / tool.end events were emitted for internal `browser_tabs` calls.
    for ev in &bus_events {
        if let RuntimeEvent::ToolStart(start) = ev {
            assert_ne!(
                start.tool_name, "browser_tabs",
                "internal browser_tabs must stay invisible on SSE"
            );
        }
    }
}

#[tokio::test]
async fn popup_opened_by_click_replaces_agent_tab_and_returns_popup_snapshot() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);

    // Morgan navigates to alpha, Jordan navigates to beta, then Morgan clicks a target="_blank" link
    // that opens https://popup.example.
    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();

    // Step 1: Morgan navigates to alpha.
    let stub_morgan_1 = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "on alpha".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "m-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://alpha.example" }),
            }),
            None,
        ],
    );
    let _ = run_one_turn(
        &bus,
        Some(&mut gateway),
        OneTurnRequest {
            conversation_id: "morgan".into(),
            parent_message_id: "u1".into(),
            user_text: "go alpha".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(None, None, &[], "go alpha"),
            byok: Some(ByokCredentials::new("stub", "secret")),
            llm: OneTurnLlmBackend::Stub(stub_morgan_1),
            tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::new(3).unwrap(),
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: client.openai_tools_wire(),
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: None,
        },
    )
    .await;

    // Step 2: Jordan navigates to beta.
    let stub_jordan = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "on beta".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "j-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://beta.example" }),
            }),
            None,
        ],
    );
    let _ = run_one_turn(
        &bus,
        Some(&mut gateway),
        OneTurnRequest {
            conversation_id: "jordan".into(),
            parent_message_id: "u2".into(),
            user_text: "go beta".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(None, None, &[], "go beta"),
            byok: Some(ByokCredentials::new("stub", "secret")),
            llm: OneTurnLlmBackend::Stub(stub_jordan),
            tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::new(3).unwrap(),
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: client.openai_tools_wire(),
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: None,
        },
    )
    .await;

    // Step 3: Morgan clicks a link that opens https://popup.example in a new tab.
    let stub_morgan_click = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "opened popup".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "m-click-popup".into(),
                tool_name: "browser_click".into(),
                arguments: json!({ "element": "external link", "ref": "e1", "opens_popup_url": "https://popup.example" }),
            }),
            None,
        ],
    )
    .with_prompt_capture();
    let _ = run_one_turn(
        &bus,
        Some(&mut gateway),
        OneTurnRequest {
            conversation_id: "morgan".into(),
            parent_message_id: "u3".into(),
            user_text: "click popup".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(None, None, &[], "click popup"),
            byok: Some(ByokCredentials::new("stub", "secret")),
            llm: OneTurnLlmBackend::Stub(stub_morgan_click.clone()),
            tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::new(3).unwrap(),
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: client.openai_tools_wire(),
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: None,
        },
    )
    .await;

    // Each agent retains a single tab in its isolated window: Morgan's adopted popup tab (at 0)
    // and Jordan's untouched tab (at 0).
    {
        let sim = fixture.state.lock().expect("sim");
        assert_eq!(
            sim.agent_tabs("morgan"),
            vec![SimTab {
                title: "Title:https://popup.example".into(),
                url: "https://popup.example".into(),
            }]
        );
        assert_eq!(
            sim.agent_tabs("jordan"),
            vec![SimTab {
                title: "Title:https://beta.example".into(),
                url: "https://beta.example".into(),
            }]
        );
    }

    // And the tool result delivered to Morgan's LLM pass after browser_click shows the popup DOM!
    let click_prompts = stub_morgan_click.captured_prompts();
    let tool_msg = click_prompts[1]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("m-click-popup"))
        .expect("tool msg");
    assert!(
        tool_msg.content.contains("DOM of https://popup.example"),
        "Morgan must receive the snapshot of the newly opened popup tab: {}",
        tool_msg.content
    );
}

#[tokio::test]
async fn deleting_an_agent_closes_its_dedicated_browser_tab() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);
    let store = open_migrated_store("delete-agent-tab");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "test-secret"),
        store,
    )
    .with_mcp_transport_client(Some(Arc::clone(&client)));
    let app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state.clone(),
    );

    // Both Morgan and Jordan navigate in their dedicated tabs.
    for (agent_id, url) in [
        (morgan.id.as_str(), "https://morgan.example"),
        (jordan.id.as_str(), "https://jordan.example"),
    ] {
        let mut gateway = Gateway::new();
        let stub = StubByokProvider::with_sequential_replies_and_tools(
            vec![String::new(), "ok".into()],
            vec![
                Some(ToolCallRequest {
                    call_id: format!("nav-{agent_id}"),
                    tool_name: "browser_navigate".into(),
                    arguments: json!({ "url": url }),
                }),
                None,
            ],
        );
        let _ = run_one_turn(
            state.event_bus(),
            Some(&mut gateway),
            OneTurnRequest {
                conversation_id: agent_id.into(),
                parent_message_id: "u1".into(),
                user_text: "go".into(),
                skill_instructions: None,
                compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
                byok: Some(ByokCredentials::new("stub", "secret")),
                llm: OneTurnLlmBackend::Stub(stub),
                tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
                offer_send_dm_to_user_tool: false,
                offer_send_to_agent_tool: false,
                offer_stay_silent_tool: false,
                dm_persist_store: None,
                group_canal_thread_id: None,
                thread_id: None,
                group_canal_reply_sanitize: None,
                assistant_message_id: None,
                assistant_message_created_at: None,
                tool_loop_max: ToolLoopMax::new(3).unwrap(),
                tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
                test_seams: krewos_runtime::OneTurnTestSeams::default(),
                mcp_openai_tools: client.openai_tools_wire(),
                mcp_tool_result_max_chars: None,
                debug_turn_id: None,
                shell_exec: None,
            },
        )
        .await;
    }

    assert_eq!(fixture.state.lock().unwrap().profiles.len(), 2);

    // Delete Jordan via HTTP API -> Jordan's isolated browser profile and window must be purged.
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/agents/{}", jordan.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("DELETE /api/agents/{id}");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let sim = fixture.state.lock().unwrap();
    assert!(
        !sim.profiles.contains_key(&jordan.id) && sim.purged_agents.contains(&jordan.id),
        "Jordan's browser profile must be purged on delete"
    );
    assert_eq!(
        sim.agent_tabs(&morgan.id),
        vec![SimTab {
            title: "Title:https://morgan.example".into(),
            url: "https://morgan.example".into(),
        }]
    );
}

#[tokio::test]
async fn concurrent_turns_across_conversations_serialize_browser_calls_per_agent_tab() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);
    let bus = RuntimeEventBus::new();

    let run_agent_seq = |agent_id: &'static str, nav_url: &'static str| {
        let bus = bus.clone();
        let client = Arc::clone(&client);
        async move {
            let mut gateway = Gateway::new();
            let stub = StubByokProvider::with_sequential_replies_and_tools(
                vec![String::new(), String::new(), "done".into()],
                vec![
                    Some(ToolCallRequest {
                        call_id: format!("{agent_id}-nav"),
                        tool_name: "browser_navigate".into(),
                        arguments: json!({ "url": nav_url }),
                    }),
                    Some(ToolCallRequest {
                        call_id: format!("{agent_id}-snap"),
                        tool_name: "browser_snapshot".into(),
                        arguments: json!({}),
                    }),
                    None,
                ],
            )
            .with_prompt_capture();
            let outcome = run_one_turn(
                &bus,
                Some(&mut gateway),
                OneTurnRequest {
                    conversation_id: agent_id.into(),
                    parent_message_id: format!("u-{agent_id}"),
                    user_text: "go".into(),
                    skill_instructions: None,
                    compiled_chat_messages: compile_turn_messages(None, None, &[], "go"),
                    byok: Some(ByokCredentials::new("stub", "secret")),
                    llm: OneTurnLlmBackend::Stub(stub.clone()),
                    tool_gateway: Some(shared_mcp_tool_gateway(client.clone())),
                    offer_send_dm_to_user_tool: false,
                    offer_send_to_agent_tool: false,
                    offer_stay_silent_tool: false,
                    dm_persist_store: None,
                    group_canal_thread_id: None,
                    thread_id: None,
                    group_canal_reply_sanitize: None,
                    assistant_message_id: None,
                    assistant_message_created_at: None,
                    tool_loop_max: ToolLoopMax::new(4).unwrap(),
                    tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
                    test_seams: krewos_runtime::OneTurnTestSeams::default(),
                    mcp_openai_tools: client.openai_tools_wire(),
                    mcp_tool_result_max_chars: None,
                    debug_turn_id: None,
                    shell_exec: None,
                },
            )
            .await;
            assert!(matches!(outcome, OneTurnOutcome::Completed { .. }));
            stub.captured_prompts()
        }
    };

    let (morgan_prompts, jordan_prompts) = tokio::join!(
        run_agent_seq("morgan", "https://morgan-concurrent.example"),
        run_agent_seq("jordan", "https://jordan-concurrent.example"),
    );

    let morgan_snap = morgan_prompts[2]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("morgan-snap"))
        .expect("morgan-snap result");
    assert!(
        morgan_snap
            .content
            .contains("DOM of https://morgan-concurrent.example"),
        "Morgan concurrent snapshot must read Morgan's tab: {}",
        morgan_snap.content
    );

    let jordan_snap = jordan_prompts[2]
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("jordan-snap"))
        .expect("jordan-snap result");
    assert!(
        jordan_snap
            .content
            .contains("DOM of https://jordan-concurrent.example"),
        "Jordan concurrent snapshot must read Jordan's tab: {}",
        jordan_snap.content
    );
}

#[tokio::test]
async fn browser_container_restart_and_krewos_restart_recover_cleanly() {
    let mut fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);

    // 1. Morgan and Jordan navigate to their sites before the restart.
    let m1 = client
        .invoke_tool_for_agent(
            Some("morgan"),
            &ToolCallRequest {
                call_id: "m1".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://morgan-before.example" }),
            },
            None,
            None,
        )
        .await
        .expect("morgan initial nav");
    assert!(matches!(
        m1.bus_events.first(),
        Some(RuntimeEvent::ToolEnd(end)) if end.ok
    ));

    let j1 = client
        .invoke_tool_for_agent(
            Some("jordan"),
            &ToolCallRequest {
                call_id: "j1".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://jordan-before.example" }),
            },
            None,
            None,
        )
        .await
        .expect("jordan initial nav");
    assert!(matches!(
        j1.bus_events.first(),
        Some(RuntimeEvent::ToolEnd(end)) if end.ok
    ));

    // 2. Simulate `docker compose restart browser`: old MCP HTTP session is gone.
    fixture.restart();

    // Jordan acts first after the browser restart: `krewos` must transparently reconnect its
    // HTTP MCP session, reset `BrowserTabState`, claim tab 0 (`about:blank`) for Jordan, and succeed.
    let j2 = client
        .invoke_tool_for_agent(
            Some("jordan"),
            &ToolCallRequest {
                call_id: "j2".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://jordan-after-restart.example" }),
            },
            None,
            None,
        )
        .await
        .expect("jordan nav after browser restart");
    match j2.bus_events.first() {
        Some(RuntimeEvent::ToolEnd(end)) => {
            assert!(
                end.ok,
                "Jordan nav after restart must succeed: {:?}",
                end.result
            );
            let text = end.result["text"].as_str().unwrap_or("");
            assert!(
                text.contains("https://jordan-after-restart.example"),
                "{text}"
            );
        }
        other => panic!("expected ToolEnd, got {other:?}"),
    }

    // Morgan acts next in Morgan's isolated window (tab 0).
    let m2 = client
        .invoke_tool_for_agent(
            Some("morgan"),
            &ToolCallRequest {
                call_id: "m2".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://morgan-after-restart.example" }),
            },
            None,
            None,
        )
        .await
        .expect("morgan nav after browser restart");
    assert!(matches!(
        m2.bus_events.first(),
        Some(RuntimeEvent::ToolEnd(end)) if end.ok
    ));

    {
        let sim = fixture.state.lock().expect("sim lock");
        assert_eq!(
            sim.agent_tabs("jordan")[0].url,
            "https://jordan-after-restart.example"
        );
        assert_eq!(
            sim.agent_tabs("morgan")[0].url,
            "https://morgan-after-restart.example"
        );
    }

    // 3. Simulate `docker compose restart krewos` while `browser` stays up:
    //    a brand new `McpTransportClient` connects to the same running `fixture`.
    let restarted_krewos_client = connect_browser_client(&fixture);
    let m3 = restarted_krewos_client
        .invoke_tool_for_agent(
            Some("morgan"),
            &ToolCallRequest {
                call_id: "m3".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://clean-start.example" }),
            },
            None,
            None,
        )
        .await
        .expect("morgan nav after krewos restart");
    assert!(matches!(
        m3.bus_events.first(),
        Some(RuntimeEvent::ToolEnd(end)) if end.ok
    ));

    {
        let sim = fixture.state.lock().expect("sim lock");
        assert_eq!(
            sim.agent_tabs("morgan").len(),
            1,
            "orphan tabs from previous krewos instance must be cleaned up: {:?}",
            sim.agent_tabs("morgan")
        );
        assert_eq!(
            sim.agent_tabs("morgan")[0].url,
            "https://clean-start.example"
        );
    }
}

#[tokio::test]
async fn isolated_profiles_do_not_share_saved_passwords_and_reset_endpoint_wipes_only_target_agent()
{
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);
    let store = open_migrated_store("isolated-passwords-and-reset");
    let morgan = store.create_agent("Morgan").expect("morgan");
    let jordan = store.create_agent("Jordan").expect("jordan");

    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "test-secret"),
        store,
    )
    .with_mcp_transport_client(Some(Arc::clone(&client)));
    let app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state.clone(),
    );

    // 1. Morgan logs into https://app.example with an admin password saved in Morgan's profile.
    let m_login = client
        .invoke_tool_for_agent(
            Some(&morgan.id),
            &ToolCallRequest {
                call_id: "m-login".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({
                    "url": "https://app.example/dashboard",
                    "save_password": "admin-write-password"
                }),
            },
            None,
            None,
        )
        .await
        .expect("morgan login");
    let m_text = match &m_login.bus_events[0] {
        RuntimeEvent::ToolEnd(e) => e.result["text"].as_str().unwrap_or(""),
        other => panic!("expected ToolEnd, got {other:?}"),
    };
    assert!(
        m_text.contains("saved_password=admin-write-password"),
        "Morgan's profile must store Morgan's saved password: {m_text}"
    );

    // 2. Jordan navigates to the exact same URL: Jordan's isolated profile must NOT see Morgan's password!
    let j_nav = client
        .invoke_tool_for_agent(
            Some(&jordan.id),
            &ToolCallRequest {
                call_id: "j-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({
                    "url": "https://app.example/dashboard"
                }),
            },
            None,
            None,
        )
        .await
        .expect("jordan nav");
    let j_text = match &j_nav.bus_events[0] {
        RuntimeEvent::ToolEnd(e) => e.result["text"].as_str().unwrap_or(""),
        other => panic!("expected ToolEnd, got {other:?}"),
    };
    assert!(
        !j_text.contains("admin-write-password"),
        "Jordan must NEVER see Morgan's saved password: {j_text}"
    );

    // 3. Jordan saves a read-only viewer password in Jordan's own profile.
    let _ = client
        .invoke_tool_for_agent(
            Some(&jordan.id),
            &ToolCallRequest {
                call_id: "j-login".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({
                    "url": "https://app.example/dashboard",
                    "save_password": "viewer-readonly-password"
                }),
            },
            None,
            None,
        )
        .await
        .expect("jordan login");

    // 4. Resetting Morgan's browser profile via POST /api/agents/{id}/browser/reset wipes Morgan's
    //    passwords and resets Morgan's window to about:blank, while leaving Jordan's untouched.
    let reset_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{}/browser/reset", morgan.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("POST /api/agents/{id}/browser/reset");
    assert_eq!(reset_resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(reset_resp.into_body(), 64 * 1024)
        .await
        .expect("read body");
    let body_json: Value = serde_json::from_slice(&body_bytes).expect("parse json");
    assert_eq!(body_json["ok"], json!(true));
    assert_eq!(body_json["agent_id"], json!(morgan.id));
    assert_eq!(
        body_json["profile_dir"],
        json!("/var/lib/krewos-browser/profiles/morgan")
    );
    assert_eq!(body_json["url"], json!("about:blank"));

    {
        let sim = fixture.state.lock().expect("sim");
        let morgan_prof = sim.profiles.get(&morgan.id).expect("morgan profile");
        assert!(
            morgan_prof.saved_passwords.is_empty(),
            "Morgan's saved passwords must be wiped on profile reset"
        );
        assert_eq!(morgan_prof.reset_count, 1);
        assert_eq!(morgan_prof.tabs[0].url, "about:blank");

        let jordan_prof = sim.profiles.get(&jordan.id).expect("jordan profile");
        assert_eq!(
            jordan_prof
                .saved_passwords
                .get("https://app.example/dashboard")
                .map(String::as_str),
            Some("viewer-readonly-password"),
            "Jordan's profile and saved password must remain untouched"
        );
    }

    // 5. Resetting an unknown agent returns 404 NOT_FOUND.
    let unknown_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/agents/nonexistent/browser/reset")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("POST unknown agent reset");
    assert_eq!(unknown_resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ui_browser_focus_locks_x11_window_to_selected_agent_while_background_agent_runs_tools() {
    let fixture = spawn_browser_fixture();
    let client = connect_browser_client(&fixture);

    // 1. User selects Morgan in the Browser UI -> X11 focus locks to Morgan.
    let tab = client
        .focus_agent_browser_tab("morgan")
        .await
        .expect("focus morgan")
        .expect("morgan tab");
    assert_eq!(tab.url, "about:blank");
    assert_eq!(
        fixture.state.lock().unwrap().focused_agent.as_deref(),
        Some("morgan")
    );

    // 2. Jordan executes `browser_navigate` and `browser_snapshot` in the background ->
    //    X11 focus must stay locked on Morgan (`_meta.focus` is false for background tool calls).
    let _ = client
        .invoke_tool_for_agent(
            Some("jordan"),
            &ToolCallRequest {
                call_id: "j-bg-nav".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://background-work.example" }),
            },
            None,
            None,
        )
        .await
        .expect("jordan background nav");
    assert_eq!(
        fixture.state.lock().unwrap().focused_agent.as_deref(),
        Some("morgan"),
        "background browser_* tool calls from Jordan must not steal X11 focus from Morgan"
    );

    // 3. User switches the Browser UI tab to Jordan -> X11 focus switches to Jordan and shows Jordan's page.
    let jordan_tab = client
        .focus_agent_browser_tab("jordan")
        .await
        .expect("focus jordan")
        .expect("jordan tab");
    assert_eq!(jordan_tab.url, "https://background-work.example");
    assert_eq!(
        fixture.state.lock().unwrap().focused_agent.as_deref(),
        Some("jordan")
    );
}

#[tokio::test]
async fn browser_console_reset_and_agent_creation_preprovision_agent_workspace_before_mcp_sidecar()
{
    let workspace_tmp = tempfile::tempdir().expect("workspace tempdir");
    let fixture = spawn_browser_fixture();
    {
        let mut st = fixture.state.lock().expect("sim state");
        st.observed_workspace_root = Some(workspace_tmp.path().to_path_buf());
    }
    let client = connect_browser_client(&fixture);
    let store = open_migrated_store("preprovision-workspace-before-browser");
    let morgan = store.create_agent("Morgan").expect("morgan");

    let shell_cfg = krewos_runtime::shell_exec::ShellExecConfig::new(
        krewos_runtime::shell_exec::SandboxIdentity::Inherit,
        workspace_tmp.path(),
    );
    let state = RuntimeApiState::with_server_byok_and_sqlite_store(
        RuntimeEventBus::new(),
        ByokCredentials::new("openrouter", "test-secret"),
        store,
    )
    .with_shell_exec_config(Some(shell_cfg.clone()))
    .with_mcp_transport_client(Some(Arc::clone(&client)));
    let app = krewos_runtime::app_router(
        leptos::config::LeptosOptions::builder()
            .output_name("krewos")
            .build(),
        state.clone(),
    );

    // 1. Recruiting a new agent via POST /api/agents immediately provisions `/workspace/<id>`.
    let create_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/agents")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"name":"Forge"}"#))
                .unwrap(),
        )
        .await
        .expect("POST /api/agents");
    assert_eq!(create_resp.status(), StatusCode::OK);
    assert!(
        workspace_tmp.path().join("forge").is_dir(),
        "recruiting Forge must immediately pre-provision <workspace_root>/forge"
    );

    // 2. Morgan existed in SQLite before any workspace access: opening `/ui/browser?agent=morgan`
    //    must create `<workspace_root>/morgan` BEFORE `@playwright/mcp` receives `browser_tabs`.
    assert!(!workspace_tmp.path().join(&morgan.id).exists());
    let ui_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/ui/browser?agent={}", morgan.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("GET /ui/browser");
    assert_eq!(ui_resp.status(), StatusCode::OK);
    assert!(
        workspace_tmp.path().join(&morgan.id).is_dir(),
        "GET /ui/browser must provision <workspace_root>/morgan"
    );
    {
        let st = fixture.state.lock().expect("sim state");
        let morgan_rpcs: Vec<_> = st
            .rpc_log
            .iter()
            .filter(|r| r.agent_id == morgan.id)
            .collect();
        assert!(!morgan_rpcs.is_empty(), "expected MCP RPCs for Morgan");
        assert!(
            morgan_rpcs.iter().all(|r| r.workspace_existed_on_rpc_entry),
            "every @playwright/mcp RPC from /ui/browser must find <workspace_root>/morgan already provisioned: {morgan_rpcs:?}"
        );
    }

    // 3. Remove `<workspace_root>/morgan` and trigger `POST /api/agents/morgan/browser/reset`:
    //    reset must also provision `<workspace_root>/morgan` BEFORE calling `@playwright/mcp`.
    std::fs::remove_dir_all(workspace_tmp.path().join(&morgan.id)).expect("rm morgan dir");
    fixture.state.lock().expect("sim state").rpc_log.clear();
    let reset_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/agents/{}/browser/reset", morgan.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("POST /api/agents/morgan/browser/reset");
    assert_eq!(reset_resp.status(), StatusCode::OK);
    assert!(
        workspace_tmp.path().join(&morgan.id).is_dir(),
        "POST /api/agents/{{id}}/browser/reset must provision <workspace_root>/morgan"
    );
    {
        let st = fixture.state.lock().expect("sim state");
        assert!(!st.rpc_log.is_empty());
        assert!(
            st.rpc_log.iter().all(|r| r.workspace_existed_on_rpc_entry),
            "every @playwright/mcp RPC from browser/reset must find <workspace_root>/morgan already provisioned: {:?}",
            st.rpc_log
        );
    }

    // 4. Remove `<workspace_root>/morgan` and run an agent turn invoking `browser_navigate`:
    //    the agent loop must provision `<workspace_root>/morgan` BEFORE dispatching to `@playwright/mcp`.
    std::fs::remove_dir_all(workspace_tmp.path().join(&morgan.id)).expect("rm morgan dir");
    fixture.state.lock().expect("sim state").rpc_log.clear();

    let bus = RuntimeEventBus::new();
    let mut gateway = Gateway::new();
    let stub = StubByokProvider::with_sequential_replies_and_tools(
        vec![String::new(), "Done.".into()],
        vec![
            Some(ToolCallRequest {
                call_id: "nav-1".into(),
                tool_name: "browser_navigate".into(),
                arguments: json!({ "url": "https://example.org" }),
            }),
            None,
        ],
    );
    let turn_outcome = run_one_turn(
        &bus,
        Some(&mut gateway),
        OneTurnRequest {
            conversation_id: morgan.id.clone(),
            parent_message_id: "msg-preprovision".into(),
            user_text: "Open example.org".into(),
            skill_instructions: None,
            compiled_chat_messages: compile_turn_messages(None, None, &[], "Open example.org"),
            byok: Some(ByokCredentials::new("openrouter", "test-secret")),
            llm: OneTurnLlmBackend::Stub(stub),
            tool_gateway: Some(shared_mcp_tool_gateway(Arc::clone(&client))),
            offer_send_dm_to_user_tool: false,
            offer_send_to_agent_tool: false,
            offer_stay_silent_tool: false,
            dm_persist_store: None,
            group_canal_thread_id: None,
            thread_id: None,
            group_canal_reply_sanitize: None,
            assistant_message_id: None,
            assistant_message_created_at: None,
            tool_loop_max: ToolLoopMax::new(4).expect("max"),
            tool_time_budget_secs: krewos_runtime::AgentToolTimeBudgetSecs::DEFAULT,
            test_seams: krewos_runtime::OneTurnTestSeams::default(),
            mcp_openai_tools: client.openai_tools_wire(),
            mcp_tool_result_max_chars: None,
            debug_turn_id: None,
            shell_exec: Some(Arc::new(shell_cfg)),
        },
    )
    .await;
    assert!(matches!(turn_outcome, OneTurnOutcome::Completed { .. }));
    assert!(
        workspace_tmp.path().join(&morgan.id).is_dir(),
        "agent browser_* tool call must provision <workspace_root>/morgan"
    );
    {
        let st = fixture.state.lock().expect("sim state");
        assert!(!st.rpc_log.is_empty());
        assert!(
            st.rpc_log.iter().all(|r| r.workspace_existed_on_rpc_entry),
            "every @playwright/mcp RPC from agent browser_* tool call must find <workspace_root>/morgan already provisioned: {:?}",
            st.rpc_log
        );
    }
}
