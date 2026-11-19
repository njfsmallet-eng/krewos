//! Integration: turn ingress emits correlated `turn.start` / `turn.end` log lines.

use std::sync::{Arc, Mutex};

use krewos_runtime::{PostTurnBody, RuntimeApiState, RuntimeEventBus, run_turn_ingress};

fn install_log_capture() -> (Arc<Mutex<Vec<u8>>>, crate::trace_capture::TraceCaptureGuard) {
    let guard = crate::trace_capture::subscribe();
    (guard.buf(), guard)
}

#[tokio::test]
async fn agent_turn_without_byok_logs_turn_start_and_end() {
    let (buf, _guard) = install_log_capture();
    let state = RuntimeApiState::new(RuntimeEventBus::new());
    let body = PostTurnBody {
        agent_id: Some("agent-trace-test".into()),
        message: "hello".into(),
        thread_id: None,
        skill_id: None,
        attachment_ids: Vec::new(),
    };
    let _ = run_turn_ingress(&state, body).await;
    let bytes = buf.lock().expect("log lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("turn.start"),
        "expected turn.start in logs, got:\n{text}"
    );
    assert!(
        text.contains("turn.end"),
        "expected turn.end in logs, got:\n{text}"
    );
    assert!(
        text.contains("refused_missing_byok"),
        "expected refused_missing_byok in turn.end, got:\n{text}"
    );
    assert!(
        text.contains("turn_id=\"turn-"),
        "expected turn_id field, got:\n{text}"
    );
}
