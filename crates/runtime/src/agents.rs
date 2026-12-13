//! `POST` / `GET /api/agents` — agent roster with genesis profile (name, title, description, persona).

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use krewos_domain::persona::{
    AGENT_DESCRIPTION_MAX_CHARS, AGENT_TITLE_MAX_CHARS, Persona, PersonaTraits, TraitLevel,
    temperament_sentence,
};
use serde::{Deserialize, Serialize};

use crate::api_http_errors::{ApiPath, ApiQuery, api_error, parse_json_body, store_error_response};
use crate::api_state::RuntimeApiState;
use crate::application_services::{self, AgentServiceError};
use crate::openai_compat::{ChatCompletionMessage, OpenAiCompatProvider};
use crate::store::{Agent, DEFAULT_TRANSCRIPT_PAGE_LIMIT, StoreError};
use crate::thread_messages::{TranscriptPageQuery, store_list_error_response};

pub use crate::application_services::{CreateAgent as PostAgentBody, PatchAgent as PatchAgentBody};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OptimizeAgentProfileBody {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub rank: Option<String>,
    pub energy: Option<u8>,
    pub warmth: Option<u8>,
    pub rigor: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OptimizeAgentProfileResponse {
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentPublicJson {
    pub id: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub persona: Persona,
}

impl From<Agent> for AgentPublicJson {
    fn from(agent: Agent) -> Self {
        Self {
            id: agent.id,
            name: agent.name,
            title: agent.title,
            description: agent.description,
            persona: agent.persona,
        }
    }
}

fn invalid_agent_name(detail: &str) -> axum::response::Response {
    api_error(StatusCode::BAD_REQUEST, "invalid_name", detail)
}

fn agent_bad_request(error: &str, detail: &str) -> axum::response::Response {
    api_error(StatusCode::BAD_REQUEST, error, detail)
}

fn patch_agent_name_refused() -> axum::response::Response {
    agent_bad_request(
        "agent_name_immutable",
        "Agent display name is fixed at creation and cannot be changed",
    )
}

/// `GET /api/agents` — roster (`[{ id, name, title, description, persona }, …]`).
pub async fn list_agents(State(state): State<RuntimeApiState>) -> impl IntoResponse {
    match state.call_store(|store| store.list_agents()).await {
        Ok(rows) => {
            let agents = rows
                .into_iter()
                .map(AgentPublicJson::from)
                .collect::<Vec<_>>();
            (StatusCode::OK, Json(agents)).into_response()
        }
        Err(err) => store_error_response(err),
    }
}

/// `POST /api/agents` — create one agent (server slug id, trimmed name, persona seed = id).
pub async fn post_agent(State(state): State<RuntimeApiState>, body: Bytes) -> impl IntoResponse {
    let parsed: PostAgentBody = match parse_json_body(&body) {
        Ok(body) => body,
        Err(response) => return *response,
    };

    match application_services::create_agent(&state, parsed).await {
        Ok(agent) => (StatusCode::OK, Json(AgentPublicJson::from(agent))).into_response(),
        Err(AgentServiceError::InvalidName { detail }) => invalid_agent_name(&detail),
        Err(AgentServiceError::Store(err)) => store_create_agent_error_response(err),
    }
}

/// `PATCH /api/agents/{id}` — update title, description, and/or persona (name and seed unchanged).
pub async fn patch_agent(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    body: Bytes,
) -> impl IntoResponse {
    let raw: serde_json::Value = match parse_json_body(&body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    if raw
        .as_object()
        .is_some_and(|fields| fields.contains_key("name"))
    {
        return patch_agent_name_refused();
    }
    let parsed: PatchAgentBody = match serde_json::from_value(raw) {
        Ok(body) => body,
        Err(err) => {
            return crate::api_http_errors::json_deserialize_error_response(&err);
        }
    };

    match application_services::patch_agent(&state, agent_id, parsed).await {
        Ok(agent) => (StatusCode::OK, Json(AgentPublicJson::from(agent))).into_response(),
        Err(err) => store_patch_agent_error_response(err),
    }
}

/// `DELETE /api/agents/{id}` — fail-closed when a group would drop below two members.
pub async fn delete_agent(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
) -> impl IntoResponse {
    let deleting_id = agent_id.clone();
    match state
        .call_store(move |store| {
            let sandbox_uid = store.get_agent(&deleting_id).ok().map(|a| a.sandbox_uid);
            store.delete_agent(&deleting_id)?;
            Ok(sandbox_uid)
        })
        .await
    {
        Ok(sandbox_uid) => {
            state.cancel_dm_turns(None, Some(&agent_id));
            // Slugs are reused: a later agent with the same name must not inherit this memory
            // or sandbox workspace directory.
            let remove_id = agent_id.clone();
            match tokio::task::spawn_blocking(move || {
                crate::agent_memory::remove_agent_data_dir(&remove_id)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!(agent_id = %agent_id, error = %err, "agent.data_dir_remove_failed")
                }
                Err(err) => {
                    tracing::warn!(agent_id = %agent_id, error = %err, "agent.data_dir_remove_task_failed")
                }
            }
            state
                .terminal_manager()
                .close_agent_sessions(&agent_id)
                .await;
            if let Some(shell_cfg) = state.shell_exec_config() {
                shell_cfg.lsp_manager().purge_agent(&agent_id).await;
            }
            if let Some(uid) = sandbox_uid {
                let _ = tokio::task::spawn_blocking(move || {
                    crate::shell_exec::kill_all_processes_for_uid(uid);
                })
                .await;
            }
            let cleanup_identity = state.workspace_sandbox_identity_for_agent_uid(sandbox_uid);
            if let Err(err) = crate::shell_exec::remove_agent_workspace_dir(
                state.workspace_root(),
                cleanup_identity,
                &agent_id,
            )
            .await
            {
                tracing::warn!(
                    agent_id = %agent_id,
                    error = %err,
                    "agent.workspace_dir_remove_failed"
                );
            }
            if let Some(mcp_client) = state.mcp_transport_client() {
                mcp_client.close_agent_browser_tab(&agent_id).await;
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => store_error_response(err),
    }
}

/// `POST /api/agents/{id}/browser/reset` — wipe the agent's isolated browser profile
/// (saved passwords, cookies, sessions, and open tabs) and restart a clean `about:blank` window.
pub async fn post_reset_agent_browser_profile(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
) -> impl IntoResponse {
    let check_id = agent_id.clone();
    let agent = match state
        .call_store(move |store| store.get_agent(&check_id))
        .await
    {
        Ok(agent) => agent,
        Err(err) => return store_error_response(err),
    };

    let Some(mcp_client) = state.mcp_transport_client() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "browser_unavailable",
            "Browser MCP sidecar is not configured or not connected.",
        );
    };

    if let Err(err) = state
        .ensure_agent_workspace_dir(&agent_id, Some(agent.sandbox_uid))
        .await
    {
        tracing::warn!(
            agent_id = %agent_id,
            error = %err,
            "agent.browser_reset.workspace_dir_provision_failed"
        );
    }

    match mcp_client.reset_agent_browser_profile(&agent_id).await {
        Ok(tab) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "agent_id": agent_id,
                "profile_dir": crate::browser_tabs::agent_browser_profile_dir(&agent_id),
                "url": tab.as_ref().map(|t| t.url.as_str()).unwrap_or("about:blank"),
                "title": tab.as_ref().map(|t| t.title.as_str()).unwrap_or(""),
            })),
        )
            .into_response(),
        Err(detail) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "browser_reset_failed",
            &detail,
        ),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserNavigateRequest {
    pub url: String,
}

const MAX_BROWSER_NAVIGATE_URL_BYTES: usize = 4_096;

/// `POST /api/agents/{id}/browser/navigate` — focus the agent's isolated Chromium window and
/// navigate it to an explicit HTTP(S) URL clicked by the operator in the UI.
///
/// Enforces the same SSRF & reserved-port guardrail as agent `browser_navigate` tool calls.
pub async fn post_navigate_agent_browser(
    State(state): State<RuntimeApiState>,
    ApiPath(agent_id): ApiPath<String>,
    raw_body: Bytes,
) -> impl IntoResponse {
    let body: BrowserNavigateRequest = match parse_json_body(&raw_body) {
        Ok(parsed) => parsed,
        Err(resp) => return *resp,
    };
    let url = body.url.trim();
    if url.is_empty() || url.len() > MAX_BROWSER_NAVIGATE_URL_BYTES {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_browser_url",
            "A valid HTTP(S) URL is required.",
        );
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_browser_url",
            "Only http:// and https:// URLs can be opened in the embedded browser.",
        );
    }
    if crate::permissions::engine::is_forbidden_browser_url(url) {
        return api_error(
            StatusCode::FORBIDDEN,
            "forbidden_browser_url",
            "Navigation to local files, reserved internal services, or cloud metadata endpoints is blocked. For local dev previews, use http(s)://localhost:<port>, http(s)://127.0.0.1:<port>, or http(s)://[::1]:<port> on a port in 1024-65535 excluding reserved ports (3000, 5900, 8080, 8443, 8931, 9222).",
        );
    }

    let check_id = agent_id.clone();
    let agent = match state
        .call_store(move |store| store.get_agent(&check_id))
        .await
    {
        Ok(agent) => agent,
        Err(err) => return store_error_response(err),
    };

    let Some(mcp_client) = state.mcp_transport_client() else {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "browser_unavailable",
            "Browser MCP sidecar is not configured or not connected.",
        );
    };

    if let Err(err) = state
        .ensure_agent_workspace_dir(&agent_id, Some(agent.sandbox_uid))
        .await
    {
        tracing::warn!(
            agent_id = %agent_id,
            error = %err,
            "agent.browser_navigate.workspace_dir_provision_failed"
        );
    }

    match mcp_client.navigate_agent_browser(&agent_id, url).await {
        Ok(tab) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "agent_id": agent_id,
                "url": tab.as_ref().map(|t| t.url.as_str()).unwrap_or(url),
                "title": tab.as_ref().map(|t| t.title.as_str()).unwrap_or(""),
            })),
        )
            .into_response(),
        Err(detail) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "browser_navigate_failed",
            &detail,
        ),
    }
}

/// `GET /api/threads/{id}/whispers` — private peer PMs of a canal, oldest first.
pub async fn list_thread_whispers(
    State(state): State<RuntimeApiState>,
    ApiPath(thread_id): ApiPath<String>,
    ApiQuery(query): ApiQuery<TranscriptPageQuery>,
) -> impl IntoResponse {
    let limit = query.limit.unwrap_or(DEFAULT_TRANSCRIPT_PAGE_LIMIT);
    let before = query.before;
    match state
        .call_store(move |store| {
            store.list_whispers_for_group_thread_page(&thread_id, before.as_deref(), limit)
        })
        .await
    {
        Ok(page) => {
            let mut response = (StatusCode::OK, Json(page.whispers)).into_response();
            response.headers_mut().insert(
                axum::http::header::HeaderName::from_static("x-has-more"),
                axum::http::HeaderValue::from_static(if page.has_more { "true" } else { "false" }),
            );
            if let Some(cursor) = page.next_cursor
                && let Ok(value) = axum::http::HeaderValue::from_str(&cursor)
            {
                response.headers_mut().insert(
                    axum::http::header::HeaderName::from_static("x-next-cursor"),
                    value,
                );
            }
            response
        }
        Err(err) => store_list_error_response(err),
    }
}

fn store_patch_agent_error_response(err: StoreError) -> axum::response::Response {
    match err {
        StoreError::BadRequest { detail } => {
            let code = if detail.contains("must change at least one field") {
                "empty_agent_profile_patch"
            } else {
                "invalid_agent_profile"
            };
            agent_bad_request(code, &detail)
        }
        other => store_error_response(other),
    }
}

/// The display name is validated before the store call, so remaining `BadRequest`s are profile text.
fn store_create_agent_error_response(err: StoreError) -> axum::response::Response {
    match err {
        StoreError::BadRequest { detail } => agent_bad_request("invalid_agent_profile", &detail),
        other => store_error_response(other),
    }
}

const OPTIMIZE_PROFILE_SYSTEM_PROMPT: &str = "\
You refine or generate an AI agent's vocation (`title`) and system mission (`description`) for the KrewOS multi-agent observatory.\n\
Return ONLY a single valid JSON object with two string keys: {\"title\": \"...\", \"description\": \"...\"} — no Markdown code fences, no extra keys, no commentary.\n\
Rules:\n\
1. `title`: short, punchy role badge (2 to 3 words, strictly <= 28 characters, single role only — never combine two roles with \"&\", \"/\", or \"and\", avoid filler seniority prefixes like \"Chief\" or \"Principal\", no surrounding quotes, no trailing period).\n\
2. `description`: high-signal mission and operating posture (2 to 3 crisp sentences, strictly <= 540 characters). Describe concrete responsibilities, domain mastery, and collaboration style matching the temperament.\n\
3. Language: if the user's draft title or description is written in a specific language (for example French), write BOTH `title` and `description` in that same language; otherwise write in English.\n\
4. If the draft title and description are empty, invent a fitting, concrete vocation and mission matching the callsign, rank, and temperament.";

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    trimmed
        .chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first.to_uppercase().collect::<String>() + chars.as_str()
}

pub fn fallback_optimized_profile(req: &OptimizeAgentProfileBody) -> OptimizeAgentProfileResponse {
    let energy = TraitLevel::try_from(req.energy.unwrap_or(50).min(100))
        .unwrap_or(PersonaTraits::BALANCED.energy);
    let warmth = TraitLevel::try_from(req.warmth.unwrap_or(50).min(100))
        .unwrap_or(PersonaTraits::BALANCED.warmth);
    let rigor = TraitLevel::try_from(req.rigor.unwrap_or(50).min(100))
        .unwrap_or(PersonaTraits::BALANCED.rigor);
    let traits = PersonaTraits {
        hue: PersonaTraits::BALANCED.hue,
        energy,
        warmth,
        rigor,
        ..PersonaTraits::BALANCED
    };
    let temperament = temperament_sentence(&traits);
    let is_sun = req.rank.as_deref() == Some("sun");
    let raw_title = req.title.trim().trim_end_matches('.');
    let raw_desc = req.description.trim();

    let (default_title, default_mission) = if is_sun {
        (
            "Circle Lead",
            "Orchestrates multi-agent circles, synthesizes trade-offs across specialists, and drives clear decisions with direct, actionable guidance.",
        )
    } else if rigor.get() > 66 {
        (
            "Systems Architect",
            "Audits architecture, invariants, and failure modes with precision, turning complex technical requirements into verified implementations.",
        )
    } else if warmth.get() > 66 {
        (
            "Product Strategist",
            "Shapes user journeys, clarifies product intent, and translates human workflows into clear, empathetic design and engineering decisions.",
        )
    } else if energy.get() > 66 {
        (
            "Rapid Execution Lead",
            "Drives fast technical spikes, unblocks implementation bottlenecks, and ships pragmatic solutions with high velocity.",
        )
    } else if rigor.get() <= 33 {
        (
            "Creative Research Specialist",
            "Explores unconventional approaches, maps emerging possibilities, and challenges assumptions with fresh hypotheses.",
        )
    } else {
        (
            "Mission Specialist",
            "Owns end-to-end technical analysis, problem decomposition, and pragmatic execution across the crew's shared objectives.",
        )
    };

    let title = if !raw_title.is_empty() {
        truncate_chars(&capitalize_first(raw_title), AGENT_TITLE_MAX_CHARS)
    } else if !raw_desc.is_empty() {
        let first_clause = raw_desc
            .split(['.', ',', ';', '\n', '—', ':'])
            .next()
            .unwrap_or(raw_desc)
            .trim();
        let words: Vec<&str> = first_clause.split_whitespace().take(3).collect();
        if words.is_empty() {
            default_title.to_string()
        } else {
            truncate_chars(&capitalize_first(&words.join(" ")), AGENT_TITLE_MAX_CHARS)
        }
    } else {
        default_title.to_string()
    };

    let description = if !raw_desc.is_empty() {
        let base = crate::agent_identity::sentence(&capitalize_first(raw_desc));
        let combined = if base.len() < 160 {
            format!("{base} {temperament}")
        } else {
            base
        };
        truncate_chars(&combined, AGENT_DESCRIPTION_MAX_CHARS)
    } else if !raw_title.is_empty() {
        let role = capitalize_first(raw_title);
        truncate_chars(
            &format!(
                "{role} focused on clear execution, domain rigor, and high-signal collaboration. {temperament}"
            ),
            AGENT_DESCRIPTION_MAX_CHARS,
        )
    } else {
        truncate_chars(
            &format!("{default_mission} {temperament}"),
            AGENT_DESCRIPTION_MAX_CHARS,
        )
    };

    OptimizeAgentProfileResponse { title, description }
}

fn parse_llm_optimized_profile(raw: &str) -> Option<OptimizeAgentProfileResponse> {
    let trimmed = raw.trim();
    let json_slice = if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        (start < end).then_some(&trimmed[start..=end])?
    } else {
        return None;
    };
    let parsed: OptimizeAgentProfileResponse = serde_json::from_str(json_slice).ok()?;
    let title = truncate_chars(
        parsed.title.trim().trim_end_matches('.'),
        AGENT_TITLE_MAX_CHARS,
    );
    let description = truncate_chars(parsed.description.trim(), AGENT_DESCRIPTION_MAX_CHARS);
    if title.is_empty() || description.is_empty() {
        return None;
    }
    Some(OptimizeAgentProfileResponse { title, description })
}

/// `POST /api/agents/optimize-profile` — refine or synthesize `title` and `description`.
pub async fn optimize_agent_profile(
    State(state): State<RuntimeApiState>,
    body: Bytes,
) -> impl IntoResponse {
    let parsed: OptimizeAgentProfileBody = match parse_json_body(&body) {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let fallback = fallback_optimized_profile(&parsed);

    if !state.ingress_uses_stub_llm()
        && let (Some(byok), Some(cfg)) = (state.server_byok(), state.openai_compat_config())
    {
        let api_key = byok.api_key().to_string();
        let optimize_cfg = cfg.clone().with_max_retries(
            crate::openai_compat::LLM_OPTIMIZE_PROFILE_MAX_RETRIES.min(cfg.max_retries),
        );
        let provider = OpenAiCompatProvider::new(optimize_cfg);
        let energy = parsed.energy.unwrap_or(50).min(100);
        let warmth = parsed.warmth.unwrap_or(50).min(100);
        let rigor = parsed.rigor.unwrap_or(50).min(100);
        let traits = PersonaTraits {
            hue: PersonaTraits::BALANCED.hue,
            energy: TraitLevel::try_from(energy).unwrap_or(PersonaTraits::BALANCED.energy),
            warmth: TraitLevel::try_from(warmth).unwrap_or(PersonaTraits::BALANCED.warmth),
            rigor: TraitLevel::try_from(rigor).unwrap_or(PersonaTraits::BALANCED.rigor),
            ..PersonaTraits::BALANCED
        };
        let user_prompt = format!(
            "Agent callsign: {}\nRank: {}\nTemperament: {} (energy={energy}%, warmth={warmth}%, rigor={rigor}%)\nDraft title: {}\nDraft description / notes: {}",
            if parsed.name.trim().is_empty() {
                "(unnamed)"
            } else {
                parsed.name.trim()
            },
            if parsed.rank.as_deref() == Some("sun") {
                "sun (Helios — Primary Star, Circle Lead)"
            } else {
                "orbiter (Specialist Planet)"
            },
            temperament_sentence(&traits),
            if parsed.title.trim().is_empty() {
                "(empty)"
            } else {
                parsed.title.trim()
            },
            if parsed.description.trim().is_empty() {
                "(empty)"
            } else {
                parsed.description.trim()
            },
        );
        let messages = vec![
            ChatCompletionMessage::system_user("system", OPTIMIZE_PROFILE_SYSTEM_PROMPT),
            ChatCompletionMessage::system_user("user", user_prompt),
        ];
        if let Ok(Ok(chunks)) =
            tokio::task::spawn_blocking(move || provider.complete_one_turn(&api_key, &messages))
                .await
        {
            let joined = chunks.join("");
            if let Some(refined) = parse_llm_optimized_profile(&joined) {
                return (StatusCode::OK, Json(refined)).into_response();
            }
        }
    }

    (StatusCode::OK, Json(fallback)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_profile_synthesizes_sun_and_orbiter_within_store_caps() {
        let sun = fallback_optimized_profile(&OptimizeAgentProfileBody {
            name: "Helios".into(),
            rank: Some("sun".into()),
            ..Default::default()
        });
        assert!(!sun.title.is_empty() && sun.title.chars().count() <= 28);
        assert!((2..=3).contains(&sun.title.split_whitespace().count()));
        assert!(!sun.title.contains('&') && !sun.title.contains('/'));
        assert!(
            !sun.description.is_empty()
                && sun.description.chars().count() <= AGENT_DESCRIPTION_MAX_CHARS
        );

        for (energy, warmth, rigor) in [
            (50, 50, 85),
            (50, 85, 50),
            (85, 50, 50),
            (50, 50, 20),
            (50, 50, 50),
        ] {
            let orbiter = fallback_optimized_profile(&OptimizeAgentProfileBody {
                name: "Nova".into(),
                rank: Some("orbiter".into()),
                energy: Some(energy),
                warmth: Some(warmth),
                rigor: Some(rigor),
                ..Default::default()
            });
            let words = orbiter.title.split_whitespace().count();
            assert!(
                (2..=3).contains(&words) && orbiter.title.chars().count() <= 28,
                "expected 2-3 word title <= 28 chars, got {:?}",
                orbiter.title
            );
            assert!(
                !orbiter.title.contains('&') && !orbiter.title.contains('/'),
                "fallback title must not combine roles with & or /: {:?}",
                orbiter.title
            );
        }

        let from_desc = fallback_optimized_profile(&OptimizeAgentProfileBody {
            name: "Vega".into(),
            description: "Designs resilient distributed storage engines for the crew.".into(),
            rank: Some("orbiter".into()),
            ..Default::default()
        });
        assert!(from_desc.title.split_whitespace().count() <= 3);

        assert!(OPTIMIZE_PROFILE_SYSTEM_PROMPT.contains("2 to 3 words"));
        assert!(OPTIMIZE_PROFILE_SYSTEM_PROMPT.contains("<= 28 characters"));

        let drafted = fallback_optimized_profile(&OptimizeAgentProfileBody {
            name: "Casey".into(),
            title: "expert kubernetes & aws".into(),
            description: "gère les clusters eks et l'automatisation terraform".into(),
            rank: Some("orbiter".into()),
            energy: Some(75),
            warmth: Some(45),
            rigor: Some(85),
        });
        assert_eq!(drafted.title, "Expert kubernetes & aws");
        assert!(drafted.description.starts_with("Gère les clusters eks"));
        assert!(drafted.description.chars().count() <= AGENT_DESCRIPTION_MAX_CHARS);
    }

    #[test]
    fn llm_json_parser_extracts_and_bounds_fields_even_with_fences() {
        let raw = "```json\n{\"title\": \"Cloud Security Architect.\", \"description\": \"Designs zero-trust AWS topologies and audits IAM boundaries.\"}\n```";
        let parsed = parse_llm_optimized_profile(raw).expect("valid JSON");
        assert_eq!(parsed.title, "Cloud Security Architect");
        assert_eq!(
            parsed.description,
            "Designs zero-trust AWS topologies and audits IAM boundaries."
        );
    }
}
