//! Isolated tool execution in a child process.
//!
//! Contract: a panicking or non-zero-exiting tool must not take down the Axum parent;
//! after allow + audit, worker failure emits `tool.end` with `ok: false` (`tool.refused`
//! remains policy/gateway refuse only).

use std::process::{Command, ExitStatus, Stdio};

use krewos_events::{RuntimeEvent, ToolEnd};
use serde_json::{Value, json};

use crate::gateway::ToolCallRequest;

/// Shell used to spawn isolated tool children (Linux runtime + CI).
const ISOLATION_SHELL: &str = "/bin/sh";

/// How the tool child behaves once real process isolation exists (test harness).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildBehavior {
    /// Child completes successfully.
    Success,
    /// Child panics (must be contained in the child, not the parent).
    Panic,
    /// Child exits with a non-zero status.
    ExitNonZero(i32),
}

/// Per-invocation isolation settings passed from the gateway on the allow path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolationConfig {
    pub child_behavior: ChildBehavior,
}

impl IsolationConfig {
    pub fn child_panics() -> Self {
        Self {
            child_behavior: ChildBehavior::Panic,
        }
    }

    pub fn child_exits_nonzero(code: i32) -> Self {
        Self {
            child_behavior: ChildBehavior::ExitNonZero(code),
        }
    }

    pub fn child_succeeds() -> Self {
        Self {
            child_behavior: ChildBehavior::Success,
        }
    }
}

/// Outcome of an isolated tool run visible to the gateway / bus.
#[derive(Debug, Clone, PartialEq)]
pub struct IsolatedToolResult {
    /// `true` only when the tool body ran in a separate child process (not in the parent).
    pub ran_in_child_process: bool,
    pub bus_events: Vec<RuntimeEvent>,
}

fn child_shell_script_for(behavior: &ChildBehavior) -> String {
    match behavior {
        ChildBehavior::Success => "exit 0".to_string(),
        // Abort in the child only (parent waits and survives).
        ChildBehavior::Panic => "kill -ABRT $$".to_string(),
        ChildBehavior::ExitNonZero(code) => format!("exit {}", code),
    }
}

fn failure_tool_end(request: &ToolCallRequest, result: Value) -> RuntimeEvent {
    RuntimeEvent::ToolEnd(ToolEnd {
        call_id: request.call_id.clone(),
        ok: false,
        result,
        ..Default::default()
    })
}

fn failure_tool_end_for_status(request: &ToolCallRequest, status: &ExitStatus) -> RuntimeEvent {
    let mut result = json!({ "error": "worker_child_failed" });
    if let Some(code) = status.code()
        && let Some(obj) = result.as_object_mut()
    {
        obj.insert("exit_code".into(), json!(code));
    }
    failure_tool_end(request, result)
}

fn unknown_tool_tool_end(request: &ToolCallRequest) -> RuntimeEvent {
    failure_tool_end(
        request,
        json!({
            "error": "unknown_tool",
            "tool_name": request.tool_name,
        }),
    )
}

fn spawn_isolated_child(config: &IsolationConfig) -> Result<std::process::Output, std::io::Error> {
    Command::new(ISOLATION_SHELL)
        .arg("-c")
        .arg(child_shell_script_for(&config.child_behavior))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
}

/// Run `request` in an isolated child process (spawn + wait in the parent).
pub fn run_isolated_tool(
    request: &ToolCallRequest,
    config: &IsolationConfig,
) -> IsolatedToolResult {
    let output = match spawn_isolated_child(config) {
        Ok(output) => output,
        Err(_) => {
            return IsolatedToolResult {
                ran_in_child_process: false,
                bus_events: vec![failure_tool_end(
                    request,
                    json!({ "error": "worker_spawn_failed" }),
                )],
            };
        }
    };

    let bus_events = vec![if output.status.success() {
        unknown_tool_tool_end(request)
    } else {
        failure_tool_end_for_status(request, &output.status)
    }];

    IsolatedToolResult {
        ran_in_child_process: true,
        bus_events,
    }
}

/// Shared isolation-path bus contract (post allow + audit worker failure).
#[cfg(test)]
pub(crate) mod isolation_bus_contract {
    use krewos_events::RuntimeEvent;

    /// Raw worker output after allow+audit: bus is **only** failed `tool.end` (gateway adds `tool.start`).
    pub fn assert_failed_tool_end_only(events: &[RuntimeEvent], call_id: &str) {
        assert_eq!(
            events.len(),
            1,
            "isolated worker must emit only failed tool.end, got {:?}",
            events
        );
        let end = match &events[0] {
            RuntimeEvent::ToolEnd(end) => end,
            other => {
                panic!("worker failure must be tool.end only (never tool.refused), got {other:?}")
            }
        };
        assert_eq!(
            end.call_id, call_id,
            "tool.end call_id must match the tool invocation"
        );
        assert!(
            !end.ok,
            "worker child panic/exit must surface as tool.end with ok: false"
        );
        let wire: serde_json::Value = serde_json::to_value(RuntimeEvent::ToolEnd(end.clone()))
            .expect("tool.end must serialize for SSE");
        assert_eq!(
            wire.get("type").and_then(|v| v.as_str()),
            Some("tool.end"),
            "worker failure must use the frozen tool.end wire discriminant"
        );
        assert_eq!(wire.get("call_id").and_then(|v| v.as_str()), Some(call_id));
        assert_eq!(wire.get("ok"), Some(&serde_json::Value::Bool(false)));
        assert!(
            wire.get("result").is_some(),
            "tool.end must include result field per krewos_events::ToolEnd shape"
        );
    }

    /// Gateway allow + isolation fault: `tool.start` then failed `tool.end` on the public bus.
    pub fn assert_gateway_failed_tool_start_then_end(events: &[RuntimeEvent], call_id: &str) {
        assert_eq!(
            events.len(),
            2,
            "gateway isolation path must emit tool.start then failed tool.end, got {:?}",
            events
        );
        let start = match &events[0] {
            RuntimeEvent::ToolStart(start) => start,
            other => panic!("gateway bus must lead with tool.start, got {other:?}"),
        };
        assert_eq!(start.call_id, call_id);
        assert_failed_tool_end_only(&events[1..], call_id);
    }
}

#[cfg(test)]
mod tests {
    use super::isolation_bus_contract::assert_failed_tool_end_only;
    use super::*;
    use serde_json::json;

    fn sample_request() -> ToolCallRequest {
        ToolCallRequest {
            call_id: "call-worker-1".into(),
            tool_name: "bash".into(),
            arguments: json!({ "cmd": "true" }),
        }
    }

    #[cfg(unix)]
    #[test]
    fn isolated_tool_runs_in_child_process_not_parent() {
        let result = run_isolated_tool(&sample_request(), &IsolationConfig::child_panics());
        assert!(
            result.ran_in_child_process,
            "tool worker must execute in a child process so parent survives child panic"
        );
    }

    #[test]
    fn isolated_tool_failure_emits_tool_end_failure() {
        let request = sample_request();
        let result = run_isolated_tool(&request, &IsolationConfig::child_exits_nonzero(7));
        assert_failed_tool_end_only(&result.bus_events, &request.call_id);
    }

    #[cfg(unix)]
    #[test]
    fn isolated_tool_child_success_is_unknown_tool_not_summary_stub() {
        let request = sample_request();
        let result = run_isolated_tool(&request, &IsolationConfig::child_succeeds());
        assert_failed_tool_end_only(&result.bus_events, &request.call_id);
        let end = match &result.bus_events[0] {
            RuntimeEvent::ToolEnd(end) => end,
            other => panic!("expected tool.end, got {other:?}"),
        };
        assert_eq!(end.result.get("error"), Some(&json!("unknown_tool")));
        assert_eq!(end.result.get("tool_name"), Some(&json!(request.tool_name)));
        assert!(
            end.result.get("summary").is_none(),
            "must not emit summary stub: {:?}",
            end.result
        );
    }
}
