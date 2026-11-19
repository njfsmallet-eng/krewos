//! HTTP API handlers (`/api/routines*`) and SSR console model builder (`/ui/routines`).

use serde::Deserialize;
use serde_json::json;

use super::{
    CreateRoutineInput, RoutineRow, RoutineRunStatus, RoutineRunTrigger, RoutineScheduleKind,
    RoutineStatus, RoutineTargetKind, UpdateRoutinePatch, normalize_optional_skill_id,
};

#[derive(Debug, Default, Deserialize)]
pub struct GetRoutinesQuery {
    #[serde(default)]
    pub target_kind: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub routine_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostRoutineBody {
    pub title: String,
    #[serde(default)]
    pub target_kind: RoutineTargetKind,
    pub target_id: String,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_expr: String,
    pub prompt: String,
    #[serde(default)]
    pub skill_id: Option<String>,
    #[serde(default = "default_routine_enabled")]
    pub enabled: bool,
}

fn default_routine_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchRoutineBody {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub target_kind: Option<RoutineTargetKind>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub schedule_kind: Option<RoutineScheduleKind>,
    #[serde(default)]
    pub schedule_expr: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub skill_id: Option<String>,
    #[serde(default)]
    pub clear_skill_id: bool,
    #[serde(default)]
    pub status: Option<RoutineStatus>,
}

/// `GET /api/routines` — list routines and their recent run logs.
pub async fn get_routines(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    axum::extract::Query(query): axum::extract::Query<GetRoutinesQuery>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let target_kind = match query
        .target_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match RoutineTargetKind::parse(raw) {
            Some(k) => Some(k),
            None => {
                return crate::api_http_errors::api_error(
                    axum::http::StatusCode::BAD_REQUEST,
                    "bad_request",
                    "invalid target_kind filter",
                );
            }
        },
        None => None,
    };
    let target_id = query
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let selected_id = query
        .routine_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let res = state
        .call_store(move |store| {
            let all = store.list_routines()?;
            let routines: Vec<RoutineRow> = all
                .into_iter()
                .filter(|r| {
                    target_kind.is_none_or(|k| r.target_kind == k)
                        && target_id.as_deref().is_none_or(|id| r.target_id == id)
                })
                .collect();
            let inspect_id = selected_id.or_else(|| routines.first().map(|r| r.id.clone()));
            let runs = match inspect_id.as_deref() {
                Some(id) => store.list_routine_runs(id, 20)?,
                None => Vec::new(),
            };
            Ok((routines, inspect_id, runs))
        })
        .await;

    match res {
        Ok((routines, selected_routine_id, runs)) => (
            axum::http::StatusCode::OK,
            axum::Json(json!({
                "routines": routines,
                "selected_routine_id": selected_routine_id,
                "runs": runs,
            })),
        )
            .into_response(),
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// `POST /api/routines` — create a new routine.
pub async fn post_routine(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let parsed: PostRoutineBody = match crate::api_http_errors::parse_json_body(&body) {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let now_ms = crate::clock::unix_millis(state.clock().now());
    let status = if parsed.enabled {
        RoutineStatus::Active
    } else {
        RoutineStatus::Paused
    };
    let input = CreateRoutineInput {
        title: parsed.title,
        target_kind: parsed.target_kind,
        target_id: parsed.target_id,
        schedule_kind: parsed.schedule_kind,
        schedule_expr: parsed.schedule_expr,
        prompt: parsed.prompt,
        skill_id: parsed.skill_id,
        status,
    };
    match state
        .call_store(move |store| store.create_routine(&input, now_ms))
        .await
    {
        Ok((routine, outbox)) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            (
                axum::http::StatusCode::CREATED,
                axum::Json(json!({ "id": routine.id.clone(), "routine": routine })),
            )
                .into_response()
        }
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// `PATCH /api/routines/:routine_id` — update an existing routine.
pub async fn patch_routine(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    crate::api_http_errors::ApiPath(routine_id): crate::api_http_errors::ApiPath<String>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let trimmed_id = routine_id.trim().to_string();
    if trimmed_id.is_empty() {
        return crate::api_http_errors::api_error(
            axum::http::StatusCode::BAD_REQUEST,
            "bad_request",
            "routine_id required",
        );
    }
    let parsed: PatchRoutineBody = match crate::api_http_errors::parse_json_body(&body) {
        Ok(b) => b,
        Err(resp) => return *resp,
    };
    let skill_id = if parsed.clear_skill_id {
        Some(None)
    } else {
        parsed
            .skill_id
            .map(|s| normalize_optional_skill_id(Some(&s)))
    };
    let patch = UpdateRoutinePatch {
        title: parsed.title,
        target_kind: parsed.target_kind,
        target_id: parsed.target_id,
        schedule_kind: parsed.schedule_kind,
        schedule_expr: parsed.schedule_expr,
        prompt: parsed.prompt,
        skill_id,
        status: parsed.status,
    };
    let now_ms = crate::clock::unix_millis(state.clock().now());
    match state
        .call_store(move |store| store.update_routine(&trimmed_id, &patch, now_ms))
        .await
    {
        Ok((routine, outbox)) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({ "id": routine.id.clone(), "routine": routine })),
            )
                .into_response()
        }
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// `DELETE /api/routines/:routine_id` — delete a routine and its run history.
pub async fn delete_routine(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    crate::api_http_errors::ApiPath(routine_id): crate::api_http_errors::ApiPath<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let trimmed_id = routine_id.trim().to_string();
    if trimmed_id.is_empty() {
        return crate::api_http_errors::api_error(
            axum::http::StatusCode::BAD_REQUEST,
            "bad_request",
            "routine_id required",
        );
    }
    match state
        .call_store(move |store| store.delete_routine(&trimmed_id))
        .await
    {
        Ok(outbox) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            axum::http::StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// `POST /api/routines/:routine_id/toggle` — toggle between `active` and `paused`.
pub async fn post_routine_toggle(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    crate::api_http_errors::ApiPath(routine_id): crate::api_http_errors::ApiPath<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let trimmed_id = routine_id.trim().to_string();
    if trimmed_id.is_empty() {
        return crate::api_http_errors::api_error(
            axum::http::StatusCode::BAD_REQUEST,
            "bad_request",
            "routine_id required",
        );
    }
    let now_ms = crate::clock::unix_millis(state.clock().now());
    match state
        .call_store(move |store| store.toggle_routine_status(&trimmed_id, now_ms))
        .await
    {
        Ok((routine, outbox)) => {
            state.event_bus().publish_with_seq(outbox.seq, outbox.event);
            state.routine_runtime().notify_wake();
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({ "routine": routine })),
            )
                .into_response()
        }
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// `POST /api/routines/:routine_id/run` — trigger an immediate run (`Manual`).
pub async fn post_routine_run(
    axum::extract::State(state): axum::extract::State<crate::api_state::RuntimeApiState>,
    crate::api_http_errors::ApiPath(routine_id): crate::api_http_errors::ApiPath<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let trimmed_id = routine_id.trim().to_string();
    if trimmed_id.is_empty() {
        return crate::api_http_errors::api_error(
            axum::http::StatusCode::BAD_REQUEST,
            "bad_request",
            "routine_id required",
        );
    }
    match crate::routine_worker::trigger_routine_now(&state, trimmed_id, RoutineRunTrigger::Manual)
        .await
    {
        Ok((routine, run)) => (
            axum::http::StatusCode::OK,
            axum::Json(json!({ "routine": routine, "run": run })),
        )
            .into_response(),
        Err(crate::store::StoreError::BadRequest { detail })
            if detail == "routine_already_running" =>
        {
            crate::api_http_errors::api_error(
                axum::http::StatusCode::CONFLICT,
                "routine_already_running",
                "routine is already running",
            )
        }
        Err(err) => crate::api_http_errors::store_error_response(err),
    }
}

/// Build the [`krewos_web::routines::RoutinesConsoleModel`] for `GET /ui/routines`.
pub async fn load_routines_console_model(
    state: &crate::api_state::RuntimeApiState,
    bootstrap: &krewos_web::bootstrap::ShellBootstrap,
    filter_target: &str,
    requested_routine_id: Option<&str>,
    notice: Option<String>,
) -> krewos_web::routines::RoutinesConsoleModel {
    let raw_agent = filter_target
        .trim()
        .strip_prefix("agent:")
        .unwrap_or(filter_target.trim())
        .trim();
    let selected_agent_id = if !raw_agent.is_empty() && bootstrap.agent(raw_agent).is_some() {
        raw_agent.to_string()
    } else {
        bootstrap
            .agents
            .first()
            .map(|a| a.id.clone())
            .unwrap_or_default()
    };
    let filter_trimmed = if selected_agent_id.is_empty() {
        String::new()
    } else {
        format!("agent:{selected_agent_id}")
    };
    let req_id = requested_routine_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let filter_agent = selected_agent_id.clone();
    let store_res = state
        .call_store(move |store| {
            let all = store.list_routines()?;
            let filtered: Vec<RoutineRow> = all
                .into_iter()
                .filter(|r| {
                    r.target_kind == RoutineTargetKind::Agent
                        && (filter_agent.is_empty() || r.target_id == filter_agent)
                })
                .collect();
            let selected_id = req_id
                .filter(|id| filtered.iter().any(|r| &r.id == id))
                .or_else(|| filtered.first().map(|r| r.id.clone()));
            let runs = match selected_id.as_deref() {
                Some(id) => store.list_routine_runs(id, 25)?,
                None => Vec::new(),
            };
            Ok((filtered, selected_id, runs))
        })
        .await;

    let (rows, selected_routine_id, run_rows) = match store_res {
        Ok(tuple) => tuple,
        Err(err) => {
            return krewos_web::routines::RoutinesConsoleModel {
                filter_target: filter_trimmed,
                routines: Vec::new(),
                selected_routine_id: None,
                runs: Vec::new(),
                notice: Some(err.to_string()),
            };
        }
    };

    let routines = rows
        .into_iter()
        .map(|r| {
            let (target_label, target_hue) = match r.target_kind {
                RoutineTargetKind::Agent => match bootstrap.agent(&r.target_id) {
                    Some(agent) => (agent.name.clone(), Some(agent.persona.hue())),
                    None => (r.target_id.clone(), None),
                },
            };
            let next_run_label = if r.running {
                "Running now…".to_string()
            } else {
                match r.status {
                    RoutineStatus::Paused => "Paused".to_string(),
                    RoutineStatus::Parked => "Parked (5 failures)".to_string(),
                    RoutineStatus::Completed => "Completed".to_string(),
                    RoutineStatus::Active => r
                        .next_run_at_ms
                        .map(krewos_web::routines::format_routine_timestamp_ms)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "—".to_string()),
                }
            };
            let last_run_label = r
                .last_run_at_ms
                .map(krewos_web::routines::format_routine_timestamp_ms)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Never".to_string());
            let last_error = if r.last_run_status == Some(RoutineRunStatus::Failed) {
                r.last_run_summary.clone()
            } else {
                None
            };
            let schedule_label = r.schedule_label();
            krewos_web::routines::RoutineItemView {
                id: r.id,
                title: r.title,
                target_kind: r.target_kind.as_str().to_string(),
                target_id: r.target_id,
                target_label,
                target_hue,
                prompt: r.prompt,
                skill_id: r.skill_id,
                schedule_kind: r.schedule_kind.as_str().to_string(),
                schedule_expr: r.schedule_expr,
                schedule_label,
                status: r.status.as_str().to_string(),
                is_running: r.running,
                next_run_label,
                last_run_label,
                last_run_status: r.last_run_status.map(|s| s.as_str().to_string()),
                last_error,
                consecutive_failures: r.consecutive_failures,
            }
        })
        .collect();

    let runs = run_rows
        .into_iter()
        .map(|run| krewos_web::routines::RoutineRunView {
            id: run.id,
            trigger_kind: run.trigger_kind.as_str().to_string(),
            status: run.status.as_str().to_string(),
            started_label: krewos_web::routines::format_routine_timestamp_ms(run.started_at_ms),
            duration_label: krewos_web::routines::format_routine_duration_ms(
                run.started_at_ms,
                run.finished_at_ms,
            ),
            summary: run.summary.or(run.error_code),
        })
        .collect();

    krewos_web::routines::RoutinesConsoleModel {
        filter_target: filter_trimmed,
        routines,
        selected_routine_id,
        runs,
        notice,
    }
}
