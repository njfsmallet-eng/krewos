//! Liveness (`GET /api/health`, `GET /api/health/live`) and readiness + capability reporting
//! (`GET /api/health/ready`).

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::api_state::RuntimeApiState;
use crate::mcp_transport::{McpCapabilitySnapshot, McpServerHealthStatus};
use crate::openai_compat::WireApi;
use crate::supervision::{SupervisedWorkerKind, WorkerHealthState, WorkerStatusSnapshot};

/// Overall readiness state reported by `GET /api/health/ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Ready,
    Degraded,
    NotReady,
}

/// Supervised worker snapshots included in [`ReadinessReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkersReport {
    pub sqlite: WorkerStatusSnapshot,
    pub dream_worker: WorkerStatusSnapshot,
    pub routine_worker: WorkerStatusSnapshot,
    pub attachment_purger: WorkerStatusSnapshot,
    pub group_turn_workers: WorkerStatusSnapshot,
}

/// LLM BYOK capability summary (never exposes API keys or endpoint credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCapabilityReport {
    pub configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wire_api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dream_model: Option<String>,
}

/// `shell_exec` sandbox capability summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellExecCapabilityReport {
    pub enabled: bool,
}

/// Active concurrency and queue ceilings reported in [`CapabilitiesReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsCapabilityReport {
    pub max_concurrent_turns: usize,
    pub max_concurrent_tool_calls: usize,
    pub group_queue_max: usize,
}

/// Runtime capabilities reported on `GET /api/health/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitiesReport {
    pub llm: LlmCapabilityReport,
    pub shell_exec: ShellExecCapabilityReport,
    pub mcp: McpCapabilitySnapshot,
    pub limits: LimitsCapabilityReport,
}

/// Full readiness and capability report returned by `GET /api/health/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub status: ReadinessStatus,
    pub ready: bool,
    pub shutting_down: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub workers: WorkersReport,
    pub capabilities: CapabilitiesReport,
}

fn wire_api_str(wire_api: WireApi) -> &'static str {
    match wire_api {
        WireApi::ChatCompletions => "chat_completions",
        WireApi::Responses => "responses",
        WireApi::Gemini => "gemini",
    }
}

fn build_capabilities_report(state: &RuntimeApiState) -> CapabilitiesReport {
    let has_byok = state
        .server_byok()
        .is_some_and(|creds| !creds.api_key().trim().is_empty());
    let llm_config = state.openai_compat_config();
    let dream_config = state.dream_openai_compat_config();
    let llm_configured = has_byok && (llm_config.is_some() || state.ingress_uses_stub_llm());
    let llm = LlmCapabilityReport {
        configured: llm_configured,
        wire_api: llm_config.map(|cfg| wire_api_str(cfg.wire_api).to_string()),
        model: llm_config.map(|cfg| cfg.model.clone()),
        dream_model: dream_config.map(|cfg| cfg.model.clone()),
    };
    let shell_exec = ShellExecCapabilityReport {
        enabled: state.shell_exec_config().is_some(),
    };
    let mcp = state
        .mcp_transport_client()
        .map(|client| client.capability_snapshot())
        .unwrap_or_default();
    let limits_cfg = state.turn_limits();
    let limits = LimitsCapabilityReport {
        max_concurrent_turns: limits_cfg.max_concurrent_turns.get(),
        max_concurrent_tool_calls: limits_cfg.max_concurrent_tool_calls.get(),
        group_queue_max: limits_cfg.group_queue_max.get(),
    };
    CapabilitiesReport {
        llm,
        shell_exec,
        mcp,
        limits,
    }
}

/// Public liveness check (`GET /api/health` and `GET /api/health/live`).
///
/// Answers `200 OK` (`"ok"`) while the runtime is live and not shutting down, and
/// `503 Service Unavailable` when shutting down or if the SQLite worker thread has failed.
pub async fn get_health(State(state): State<RuntimeApiState>) -> Response {
    let lifecycle = state.lifecycle();
    if lifecycle.is_shutting_down() || lifecycle.is_sqlite_worker_failed() {
        return (StatusCode::SERVICE_UNAVAILABLE, "unavailable").into_response();
    }
    if state.has_sqlite_store()
        && let Ok(service) = state.sqlite_service()
        && !service.is_worker_alive()
    {
        return (StatusCode::SERVICE_UNAVAILABLE, "unavailable").into_response();
    }
    (StatusCode::OK, "ok").into_response()
}

/// Public liveness alias (`GET /api/health/live`).
pub async fn get_health_live(state: State<RuntimeApiState>) -> Response {
    get_health(state).await
}

/// Authenticated readiness + capabilities check (`GET /api/health/ready`).
pub async fn get_health_ready(State(state): State<RuntimeApiState>) -> Response {
    let report = state.readiness_report().await;
    let status_code = if report.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status_code, Json(report)).into_response()
}

impl RuntimeApiState {
    /// Build a point-in-time [`ReadinessReport`] by probing SQLite and inspecting worker and MCP health.
    pub async fn readiness_report(&self) -> ReadinessReport {
        let lifecycle = self.lifecycle();
        let shutting_down = lifecycle.is_shutting_down();
        let sqlite_failed = lifecycle.is_sqlite_worker_failed();

        let (sqlite_worker, store_ready, not_ready_reason) = if sqlite_failed {
            (
                WorkerStatusSnapshot {
                    state: WorkerHealthState::Failed,
                    restart_count: 0,
                    last_error: Some("sqlite worker failed".to_string()),
                },
                false,
                Some("sqlite_worker_failed".to_string()),
            )
        } else if shutting_down {
            (
                WorkerStatusSnapshot {
                    state: WorkerHealthState::Stopped,
                    restart_count: 0,
                    last_error: None,
                },
                false,
                Some("shutting_down".to_string()),
            )
        } else if !self.has_sqlite_store() {
            (
                WorkerStatusSnapshot {
                    state: WorkerHealthState::Failed,
                    restart_count: 0,
                    last_error: Some("sqlite store not configured".to_string()),
                },
                false,
                Some("store_unavailable".to_string()),
            )
        } else {
            match self.call_store(|store| store.schema_version()).await {
                Ok(_version) => (
                    WorkerStatusSnapshot {
                        state: WorkerHealthState::Running,
                        restart_count: 0,
                        last_error: None,
                    },
                    true,
                    None,
                ),
                Err(err) => (
                    WorkerStatusSnapshot {
                        state: WorkerHealthState::Failed,
                        restart_count: 0,
                        last_error: Some(err.to_string()),
                    },
                    false,
                    Some("store_unavailable".to_string()),
                ),
            }
        };

        let dream_worker = lifecycle.worker_snapshot(SupervisedWorkerKind::DreamWorker);
        let routine_worker = lifecycle.worker_snapshot(SupervisedWorkerKind::RoutineWorker);
        let attachment_purger = lifecycle.worker_snapshot(SupervisedWorkerKind::AttachmentPurger);
        let group_turn_workers = lifecycle.worker_snapshot(SupervisedWorkerKind::GroupTurnWorkers);
        let capabilities = build_capabilities_report(self);

        let workers_degraded = [
            &dream_worker,
            &routine_worker,
            &attachment_purger,
            &group_turn_workers,
        ]
        .iter()
        .any(|w| {
            w.restart_count > 0
                || matches!(
                    w.state,
                    WorkerHealthState::Degraded | WorkerHealthState::Failed
                )
        });
        let mcp_degraded = capabilities
            .mcp
            .servers
            .iter()
            .any(|s| s.status != McpServerHealthStatus::Connected);

        let (ready, status) = if !store_ready || shutting_down {
            (false, ReadinessStatus::NotReady)
        } else if workers_degraded || mcp_degraded {
            (true, ReadinessStatus::Degraded)
        } else {
            (true, ReadinessStatus::Ready)
        };

        ReadinessReport {
            status,
            ready,
            shutting_down,
            reason: not_ready_reason,
            workers: WorkersReport {
                sqlite: sqlite_worker,
                dream_worker,
                routine_worker,
                attachment_purger,
                group_turn_workers,
            },
            capabilities,
        }
    }
}
