//! `/ui/*`: no-JS form posts (post / redirect / get) and the HTML fragments the script swaps in.
//!
//! Forms parse transport fields and invoke the same application commands as `/api/*`.
//! Every form answers `303 See Other` to a view;
//! a rejection adds `error=<code>`, which SSR renders as an alert. Redirect targets are always
//! rebuilt from validated ids, never taken from the request.

use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use krewos_domain::persona::{
    MoonCount, MorphVariant, Persona, PersonaTraits, PlanetBody, TraitLevel,
};
use krewos_web::bootstrap::{CosmosView, ShellBootstrap, UiNotice};
use krewos_web::composer::composer_turn_skill_id_and_message;
use krewos_web::cosmos::{GENESIS_PREVIEW_SEED, cosmos_html, field_html, stream_html};
use krewos_web::sigil::{CrewRank, SigilSize, sigil_svg};
use serde_json::{Map, Value, json};

use crate::agent_loop::OneTurnOutcome;
use crate::api_state::RuntimeApiState;
use crate::application_services::{
    self, AgentServiceError, CreateAgent, TurnSubmission, TurnSubmissionError,
};
use crate::shell_bootstrap::{ShellQuery, try_load_shell_bootstrap};
use crate::store::{StoreError, agent_slug_from_name};

const TRAIT_FIELDS: [&str; 4] = ["hue", "energy", "warmth", "rigor"];

fn form_pairs(body: &Bytes) -> Vec<(String, String)> {
    form_urlencoded::parse(body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn form_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn see_other(location: String) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
}

/// `view` with `error=<code>` appended.
fn rejected(view: &CosmosView, notice: UiNotice) -> Response {
    see_other(view.rejected_href(notice))
}

fn notice_for_turn_outcome(outcome: &OneTurnOutcome) -> Option<UiNotice> {
    match outcome {
        OneTurnOutcome::Completed { .. } => None,
        OneTurnOutcome::RefusedMissingByok => Some(UiNotice::MissingByok),
        OneTurnOutcome::FailedUpstream { .. }
        | OneTurnOutcome::RefusedSkillNotFound
        | OneTurnOutcome::RefusedAgentNotFound => Some(UiNotice::TurnRejected),
    }
}

fn notice_for_submission_error(error: &TurnSubmissionError) -> UiNotice {
    match error {
        TurnSubmissionError::Store(error) => notice_for_store(error, UiNotice::TurnRejected),
        TurnSubmissionError::ShuttingDown => UiNotice::StoreUnavailable,
        TurnSubmissionError::InProgress
        | TurnSubmissionError::QueueFull
        | TurnSubmissionError::RuntimeBusy => UiNotice::TurnInProgress,
        TurnSubmissionError::IdempotencyConflict
        | TurnSubmissionError::NotRetryable
        | TurnSubmissionError::TooManyAttachments
        | TurnSubmissionError::AttachmentsTooLarge => UiNotice::TurnRejected,
    }
}

fn notice_for_store(error: &StoreError, otherwise: UiNotice) -> UiNotice {
    match error {
        StoreError::Unavailable | StoreError::Busy | StoreError::FailClosed { .. } => {
            UiNotice::StoreUnavailable
        }
        _ => otherwise,
    }
}

fn notice_for_agent_error(error: &AgentServiceError) -> UiNotice {
    match error {
        AgentServiceError::InvalidName { .. } => UiNotice::AgentRejected,
        AgentServiceError::Store(StoreError::AgentNameTaken { .. }) => UiNotice::AgentNameTaken,
        AgentServiceError::Store(error) => notice_for_store(error, UiNotice::AgentRejected),
    }
}

/// Genesis form fields as the `POST /api/agents` JSON body; `None` when a dial is malformed or
/// only some dials are present.
fn genesis_json(pairs: &[(String, String)]) -> Option<Value> {
    let mut body = Map::new();
    body.insert(
        "name".into(),
        json!(form_value(pairs, "name").unwrap_or("")),
    );
    for key in ["title", "description"] {
        if let Some(text) = form_value(pairs, key) {
            body.insert(key.into(), json!(text));
        }
    }
    let dials: Vec<Option<&str>> = TRAIT_FIELDS
        .iter()
        .map(|key| form_value(pairs, key))
        .collect();
    if dials.iter().any(Option::is_some) {
        let mut persona = Map::new();
        for (key, raw) in TRAIT_FIELDS.iter().zip(dials) {
            let value: u64 = raw?.trim().parse().ok()?;
            persona.insert((*key).into(), json!(value));
        }
        if let Some(body_kind) = form_value(pairs, "body")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            persona.insert("body".into(), json!(body_kind));
        }
        if let Some(moons_raw) = form_value(pairs, "moons")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let moons: u64 = moons_raw.parse().ok()?;
            persona.insert("moons".into(), json!(moons));
        }
        if let Some(variant_raw) = form_value(pairs, "variant")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let variant: u64 = variant_raw.parse().ok()?;
            persona.insert("variant".into(), json!(variant));
        }
        body.insert("persona".into(), Value::Object(persona));
    }
    Some(Value::Object(body))
}

/// `POST /ui/agents` → `303 /?agent=<new id>`.
pub async fn post_ui_agent(State(state): State<RuntimeApiState>, body: Bytes) -> Response {
    let field = CosmosView::Field;
    let Some(json) = genesis_json(&form_pairs(&body)) else {
        return rejected(&field, UiNotice::AgentRejected);
    };
    let command: CreateAgent = match serde_json::from_value(json) {
        Ok(command) => command,
        Err(_) => return rejected(&field, UiNotice::AgentRejected),
    };
    match application_services::create_agent(&state, command).await {
        Ok(agent) => see_other(CosmosView::Intimate(agent.id).href()),
        Err(error) => rejected(&field, notice_for_agent_error(&error)),
    }
}

/// `POST /ui/turns` → `303` back to the DM or circle the message was breathed into.
///
/// A `/<skill> <message>` (or standalone `/<skill>`) draft becomes `skill_id` + message.
pub async fn post_ui_turn(State(state): State<RuntimeApiState>, body: Bytes) -> Response {
    let pairs = form_pairs(&body);
    let non_blank = |key| form_value(&pairs, key).filter(|v| !v.trim().is_empty());
    let mut turn = Map::new();
    let view = match (non_blank("thread_id"), non_blank("agent_id")) {
        (Some(thread_id), _) => {
            turn.insert("thread_id".into(), json!(thread_id));
            CosmosView::Circle(thread_id.to_string())
        }
        (None, Some(agent_id)) => {
            turn.insert("agent_id".into(), json!(agent_id));
            CosmosView::Intimate(agent_id.to_string())
        }
        (None, None) => return rejected(&CosmosView::Field, UiNotice::TurnRejected),
    };
    let (skill_id, message) =
        composer_turn_skill_id_and_message(form_value(&pairs, "message").unwrap_or(""), None);
    if message.trim().is_empty() {
        return rejected(&view, UiNotice::TurnRejected);
    }
    turn.insert("message".into(), json!(message));
    if let Some(skill_id) = skill_id {
        turn.insert("skill_id".into(), json!(skill_id));
    }
    let command = match serde_json::from_value(Value::Object(turn)) {
        Ok(command) => command,
        Err(_) => return rejected(&view, UiNotice::TurnRejected),
    };
    match application_services::submit_turn(&state, command).await {
        Ok(TurnSubmission::Queued { .. }) => see_other(view.href()),
        Ok(TurnSubmission::Executed(success)) => match notice_for_turn_outcome(&success.outcome) {
            None => see_other(view.href()),
            Some(notice) => rejected(&view, notice),
        },
        Err(error) => rejected(&view, notice_for_submission_error(&error)),
    }
}

/// `POST /ui/turns/retry` → `303` back to the DM or circle after retrying an interrupted/failed turn.
pub async fn post_ui_turn_retry(State(state): State<RuntimeApiState>, body: Bytes) -> Response {
    let pairs = form_pairs(&body);
    let non_blank = |key| form_value(&pairs, key).filter(|v| !v.trim().is_empty());
    let view = match (non_blank("thread_id"), non_blank("agent_id")) {
        (Some(thread_id), _) => CosmosView::Circle(thread_id.to_string()),
        (None, Some(agent_id)) => CosmosView::Intimate(agent_id.to_string()),
        (None, None) => CosmosView::Field,
    };
    let Some(turn_id) = non_blank("turn_id") else {
        return rejected(&view, UiNotice::TurnRejected);
    };
    match application_services::retry_turn(&state, turn_id.to_string()).await {
        Ok(TurnSubmission::Queued { .. }) => see_other(view.href()),
        Ok(TurnSubmission::Executed(success)) => match notice_for_turn_outcome(&success.outcome) {
            None => see_other(view.href()),
            Some(notice) => rejected(&view, notice),
        },
        Err(error) => rejected(&view, notice_for_submission_error(&error)),
    }
}

/// `POST /ui/turns/stop` → `303` back to the DM or circle after stopping any running/queued turn.
pub async fn post_ui_turn_stop(State(state): State<RuntimeApiState>, body: Bytes) -> Response {
    let pairs = form_pairs(&body);
    let non_blank = |key| form_value(&pairs, key).filter(|v| !v.trim().is_empty());
    let (view, command) = match (non_blank("thread_id"), non_blank("agent_id")) {
        (Some(thread_id), _) => (
            CosmosView::Circle(thread_id.to_string()),
            crate::turns::PostTurnStopBody {
                agent_id: None,
                thread_id: Some(thread_id.to_string()),
            },
        ),
        (None, Some(agent_id)) => (
            CosmosView::Intimate(agent_id.to_string()),
            crate::turns::PostTurnStopBody {
                agent_id: Some(agent_id.to_string()),
                thread_id: None,
            },
        ),
        (None, None) => return rejected(&CosmosView::Field, UiNotice::TurnRejected),
    };
    match application_services::stop_turn(&state, command).await {
        Ok(_) => see_other(view.href()),
        Err(error) => rejected(&view, notice_for_submission_error(&error)),
    }
}

/// `POST /ui/circles` (repeated `members`, optional `thread_id` + `title`) → `303 /?circle=<thread id>`.
pub async fn post_ui_circle(State(state): State<RuntimeApiState>, body: Bytes) -> Response {
    let pairs = form_pairs(&body);
    let thread_id = form_value(&pairs, "thread_id")
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let title = form_value(&pairs, "title").map(str::to_string);
    let members: Vec<String> = pairs
        .into_iter()
        .filter(|(key, _)| key == "members")
        .map(|(_, value)| value)
        .collect();
    if let Some(thread_id) = thread_id {
        let view = CosmosView::Circle(thread_id.clone());
        match application_services::update_group(&state, thread_id, title, members).await {
            Ok((thread, _)) => see_other(CosmosView::Circle(thread.id).href()),
            Err(error) => rejected(&view, notice_for_store(&error, UiNotice::CircleRejected)),
        }
    } else {
        let field = CosmosView::Field;
        match application_services::create_group_with_title(&state, title, members).await {
            Ok((thread, _)) => see_other(CosmosView::Circle(thread.id).href()),
            Err(error) => rejected(&field, notice_for_store(&error, UiNotice::CircleRejected)),
        }
    }
}

fn html(body: String) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}

/// Bootstrap for a fragment: 503 without a store, 404 when the addressed target is unknown.
async fn fragment_bootstrap(
    state: &RuntimeApiState,
    raw_query: Option<String>,
) -> Result<ShellBootstrap, StatusCode> {
    if !state.has_sqlite_store() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let query = ShellQuery::parse(raw_query.as_deref().unwrap_or(""));
    let requested = query.requested_view();
    let bootstrap = try_load_shell_bootstrap(state, &query)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if bootstrap.view != requested {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(bootstrap)
}

/// `GET /ui/constellation?agent=|circle=` → `section[data-field]`.
pub async fn get_ui_constellation(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    match fragment_bootstrap(&state, query).await {
        Ok(bootstrap) => html(field_html(&bootstrap)),
        Err(status) => status.into_response(),
    }
}

/// `GET /ui/cosmos?agent=|circle=&error=` → the whole `main.cosmos` (navigation without reload).
pub async fn get_ui_cosmos(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    match fragment_bootstrap(&state, query).await {
        Ok(bootstrap) => html(cosmos_html(&bootstrap)),
        Err(status) => status.into_response(),
    }
}

/// `GET /ui/stream?agent=|circle=` → `section.stream`.
pub async fn get_ui_stream(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    match fragment_bootstrap(&state, query).await {
        Ok(bootstrap) => html(stream_html(&bootstrap)),
        Err(status) => status.into_response(),
    }
}

/// `GET /ui/sigil?name=&rigor=&rank=` → genesis preview SVG (structure only depends on these;
/// `rank` is `sun` or `orbiter`, the default).
pub async fn get_ui_sigil(RawQuery(query): RawQuery) -> Response {
    let pairs: Vec<(String, String)> =
        form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
    let slug = agent_slug_from_name(form_value(&pairs, "name").unwrap_or("").trim());
    let seed = if slug.is_empty() {
        GENESIS_PREVIEW_SEED.to_string()
    } else {
        slug
    };
    let mut traits = PersonaTraits::BALANCED;
    if let Some(raw) = form_value(&pairs, "rigor") {
        let Some(rigor) = raw
            .trim()
            .parse::<u8>()
            .ok()
            .and_then(|r| TraitLevel::try_from(r).ok())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        traits.rigor = rigor;
    }
    if let Some(raw) = form_value(&pairs, "body")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(body_kind) = PlanetBody::from_name(raw) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        traits.body = Some(body_kind);
    }
    if let Some(raw) = form_value(&pairs, "moons")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(moons) = raw
            .parse::<u8>()
            .ok()
            .and_then(|m| MoonCount::try_from(m).ok())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        traits.moons = Some(moons);
    }
    if let Some(raw) = form_value(&pairs, "variant")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(variant) = raw
            .parse::<u16>()
            .ok()
            .and_then(|v| MorphVariant::try_from(v).ok())
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        traits.variant = Some(variant);
    }
    let rank = match form_value(&pairs, "rank") {
        None => CrewRank::Orbiter,
        Some(raw) => match CrewRank::from_name(raw.trim()) {
            Some(rank) => rank,
            None => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/svg+xml")],
        sigil_svg(&Persona::new(seed, traits), rank, SigilSize::Genesis),
    )
        .into_response()
}

async fn load_console_bootstrap_and_query(
    state: &RuntimeApiState,
    query: Option<&str>,
) -> Result<
    (
        krewos_web::bootstrap::ShellBootstrap,
        Vec<(String, String)>,
        Option<String>,
    ),
    StatusCode,
> {
    if !state.has_sqlite_store() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let pairs: Vec<(String, String)> = form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let Ok(bootstrap) = try_load_shell_bootstrap(state, &ShellQuery::default()).await else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let notice = form_value(&pairs, "notice")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((bootstrap, pairs, notice))
}

/// `GET /ui/workspace?agent=<id>&dir=<rel>&file=<rel>&hidden=0|1&sort=alpha|recent&notice=<text>` → `.workspace__console`.
pub async fn get_ui_workspace(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let requested_agent = form_value(&pairs, "agent").map(str::trim).unwrap_or("");
    let selected_agent_id =
        if !requested_agent.is_empty() && bootstrap.agent(requested_agent).is_some() {
            requested_agent.to_string()
        } else {
            bootstrap
                .agents
                .first()
                .map(|a| a.id.clone())
                .unwrap_or_default()
        };
    let dir = form_value(&pairs, "dir")
        .or_else(|| form_value(&pairs, "path"))
        .unwrap_or("");
    let file = form_value(&pairs, "file").filter(|s| !s.trim().is_empty());
    let show_hidden = true;
    let sort_order = krewos_web::workspace::WorkspaceSortOrder::parse(form_value(&pairs, "sort"));

    let model = crate::workspace::load_workspace_console_model(
        &state,
        &selected_agent_id,
        dir,
        file,
        show_hidden,
        sort_order,
        notice,
    )
    .await;
    html(krewos_web::workspace::workspace_console_html(
        &bootstrap, &model,
    ))
}

/// `GET /ui/browser?agent=<id>&notice=<text>` → `.browser__console`.
pub async fn get_ui_browser(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let requested_agent = form_value(&pairs, "agent").map(str::trim).unwrap_or("");
    let selected_agent_id =
        if !requested_agent.is_empty() && bootstrap.agent(requested_agent).is_some() {
            requested_agent.to_string()
        } else {
            krewos_web::browser::BrowserConsoleModel::from_bootstrap(&bootstrap).selected_agent_id
        };

    let model = match state.mcp_transport_client() {
        Some(mcp_client) => {
            if let Err(err) = state
                .ensure_agent_workspace_dir(&selected_agent_id, None)
                .await
            {
                tracing::warn!(
                    agent_id = %selected_agent_id,
                    error = %err,
                    "ui.browser.workspace_dir_provision_failed"
                );
            }
            match mcp_client.focus_agent_browser_tab(&selected_agent_id).await {
                Ok(Some(tab)) => krewos_web::browser::BrowserConsoleModel {
                    selected_agent_id,
                    connected: true,
                    tab_index: Some(tab.index),
                    tab_title: tab.title,
                    tab_url: tab.url,
                    tab_crashed: tab.crashed,
                    notice,
                },
                Ok(None) => krewos_web::browser::BrowserConsoleModel {
                    selected_agent_id,
                    connected: true,
                    tab_index: None,
                    tab_title: String::new(),
                    tab_url: String::new(),
                    tab_crashed: false,
                    notice,
                },
                Err(_) => krewos_web::browser::BrowserConsoleModel {
                    selected_agent_id,
                    connected: false,
                    tab_index: None,
                    tab_title: String::new(),
                    tab_url: String::new(),
                    tab_crashed: false,
                    notice,
                },
            }
        }
        None => krewos_web::browser::BrowserConsoleModel {
            selected_agent_id,
            connected: false,
            tab_index: None,
            tab_title: String::new(),
            tab_url: String::new(),
            tab_crashed: false,
            notice,
        },
    };

    html(krewos_web::browser::browser_console_html(
        &bootstrap, &model,
    ))
}

/// `GET /ui/routines?filter=<target>&routine=<id>&notice=<text>` → `.routines__console`.
pub async fn get_ui_routines(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let filter_target = form_value(&pairs, "filter").map(str::trim).unwrap_or("");
    let requested_routine_id = form_value(&pairs, "routine")
        .or_else(|| form_value(&pairs, "routine_id"))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let model = crate::routines::load_routines_console_model(
        &state,
        &bootstrap,
        filter_target,
        requested_routine_id,
        notice,
    )
    .await;
    html(krewos_web::routines::routines_console_html(
        &bootstrap, &model,
    ))
}

/// `GET /ui/vault?filter=<scope>&notice=<text>` → `.vault__console`.
pub async fn get_ui_vault(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let filter_scope = form_value(&pairs, "filter").map(str::trim).unwrap_or("");

    let model =
        crate::vault::load_vault_console_model(&state, &bootstrap, filter_scope, notice).await;
    html(krewos_web::vault::vault_console_html(&bootstrap, &model))
}

/// `GET /ui/terminal?agent=<id>&tab=<id>&dir=<rel>&drawer=0|1&notice=<text>` → `.terminal__console`.
pub async fn get_ui_terminal(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let requested_agent = form_value(&pairs, "agent").map(str::trim).unwrap_or("");
    let selected_agent_id =
        if !requested_agent.is_empty() && bootstrap.agent(requested_agent).is_some() {
            requested_agent.to_string()
        } else {
            krewos_web::terminal::TerminalConsoleModel::from_bootstrap(&bootstrap).selected_agent_id
        };
    let requested_tab = form_value(&pairs, "tab")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let requested_dir = form_value(&pairs, "dir")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let drawer_open = match form_value(&pairs, "drawer") {
        Some("0" | "false") => Some(false),
        Some("1" | "true") => Some(true),
        _ => None,
    };

    let model = crate::terminal::load_terminal_console_model(
        &state,
        &bootstrap,
        &selected_agent_id,
        requested_tab,
        requested_dir,
        drawer_open,
        notice,
    )
    .await;
    html(krewos_web::terminal::terminal_console_html(
        &bootstrap, &model,
    ))
}

/// `GET /ui/permissions?scope=<agent:id>&sim_tool=<name>&sim_input=<text>&notice=<text>` → `.permissions__console`.
pub async fn get_ui_permissions(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let requested_scope = form_value(&pairs, "scope").map(str::trim).unwrap_or("");
    let sim_tool = form_value(&pairs, "sim_tool").map(str::trim);
    let sim_input = form_value(&pairs, "sim_input");

    let model = crate::permissions::http::load_permissions_console_model(
        &state,
        &bootstrap,
        requested_scope,
        sim_tool,
        sim_input,
        notice,
    )
    .await;
    html(krewos_web::permissions::permissions_console_html(
        &bootstrap, &model,
    ))
}

/// `GET /ui/diff?agent=<agent_id>&entry=<entry_id>` → `.diff-modal__console`.
pub async fn get_ui_diff(
    State(state): State<RuntimeApiState>,
    RawQuery(query): RawQuery,
) -> Response {
    let (bootstrap, pairs, _notice) =
        match load_console_bootstrap_and_query(&state, query.as_deref()).await {
            Ok(loaded) => loaded,
            Err(status) => return status.into_response(),
        };
    let agent_id = form_value(&pairs, "agent").map(str::trim).unwrap_or("");
    let entry_id = form_value(&pairs, "entry").map(str::trim).unwrap_or("");
    let model = crate::permissions::http::load_diff_modal_model(&state, agent_id, entry_id).await;
    html(krewos_web::diff::diff_console_html(&bootstrap, &model))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(raw: &str) -> Vec<(String, String)> {
        form_pairs(&Bytes::from(raw.to_string()))
    }

    #[test]
    fn genesis_json_requires_all_dials_or_none() {
        assert_eq!(
            genesis_json(&pairs("name=Nova")),
            Some(json!({ "name": "Nova" }))
        );
        assert_eq!(
            genesis_json(&pairs("name=Nova&hue=1&energy=2&warmth=3&rigor=4&title=T")),
            Some(json!({
                "name": "Nova", "title": "T",
                "persona": { "hue": 1, "energy": 2, "warmth": 3, "rigor": 4 }
            }))
        );
        assert_eq!(genesis_json(&pairs("name=Nova&hue=1")), None);
        assert_eq!(
            genesis_json(&pairs("name=Nova&hue=-1&energy=2&warmth=3&rigor=4")),
            None
        );
    }

    #[test]
    fn rejection_keeps_the_view_and_appends_the_code() {
        let response = rejected(&CosmosView::Intimate("nova".into()), UiNotice::TurnRejected);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some("/?agent=nova&error=turn-rejected")
        );
    }

    #[test]
    fn typed_turn_refusals_distinguish_configuration_busy_and_storage_failures() {
        assert_eq!(
            notice_for_turn_outcome(&OneTurnOutcome::RefusedMissingByok),
            Some(UiNotice::MissingByok)
        );
        assert_eq!(
            notice_for_submission_error(&TurnSubmissionError::InProgress),
            UiNotice::TurnInProgress
        );
        assert_eq!(
            notice_for_submission_error(&TurnSubmissionError::Store(StoreError::Unavailable)),
            UiNotice::StoreUnavailable
        );
        assert_eq!(
            notice_for_submission_error(&TurnSubmissionError::Store(StoreError::BadRequest {
                detail: "x".into()
            })),
            UiNotice::TurnRejected
        );
    }

    #[test]
    fn unknown_agent_failures_remain_agent_rejected() {
        let notice = notice_for_agent_error(&AgentServiceError::Store(StoreError::Internal {
            detail: "made_up_code".into(),
        }));
        assert_eq!(notice, UiNotice::AgentRejected);
    }

    #[test]
    fn invalid_agent_names_remain_agent_rejected() {
        let notice = notice_for_agent_error(&AgentServiceError::InvalidName { detail: "x".into() });
        assert_eq!(notice, UiNotice::AgentRejected);
    }

    #[test]
    fn agent_error_detail_text_cannot_impersonate_a_name_conflict() {
        let notice = notice_for_agent_error(&AgentServiceError::Store(StoreError::BadRequest {
            detail: "agent_name_taken".into(),
        }));
        assert_eq!(notice, UiNotice::AgentRejected);
    }
}
