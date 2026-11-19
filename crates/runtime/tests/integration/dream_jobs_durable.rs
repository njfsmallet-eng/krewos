//! Durable dream jobs: debounce, persistence across restarts, backoff, crash recovery.
//! Driven by a `ManualClock`; the failing LLM points at a closed local port (no network).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use krewos_events::{AgentState, RuntimeEvent};
use krewos_runtime::clock::{Clock, ManualClock, unix_millis};
use krewos_runtime::dream_jobs::{DreamJobRow, DreamJobStatus};
use krewos_runtime::ids::AgentId;
use krewos_runtime::store::SqliteStore;
use krewos_runtime::{
    ByokCredentials, OpenAiCompatConfig, RuntimeApiState, RuntimeEventBus, enqueue_dream_for_agent,
    run_due_dream_jobs_blocking, scoped_data_dir_env_for_test,
};

const TEST_BYOK_SECRET: &str = "krewos-dream-jobs-byok-not-real";
const T0: u64 = 2_000_000_000;

struct DataDir {
    path: PathBuf,
    _guard: krewos_runtime::ScopedDataDirEnv,
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn data_dir(label: &str) -> DataDir {
    let path =
        crate::test_temp_dir().join(format!("krewos-dream-jobs-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("dir");
    let guard = scoped_data_dir_env_for_test(&path);
    DataDir {
        path,
        _guard: guard,
    }
}

/// Store with one agent whose 1:1 thread has one unread turn (user + assistant rows).
fn seed(dir: &Path) -> String {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent = store.create_agent("Sleeper").expect("agent");
    let thread = store.create_thread(&agent.id).expect("thread");
    store
        .append_turn_messages_for_agent(&agent.id, &thread.id, "durable-fact", "ok")
        .expect("dm turn");
    agent.id
}

fn state(dir: &Path, clock: &Arc<ManualClock>) -> RuntimeApiState {
    let store = SqliteStore::open(dir.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    RuntimeApiState::with_server_byok_stub_llm(
        RuntimeEventBus::new(),
        ByokCredentials::new("llm", TEST_BYOK_SECRET),
    )
    .with_attached_sqlite_store(store)
    .with_clock(Arc::clone(clock) as Arc<dyn Clock>)
}

fn job(state: &RuntimeApiState, agent_id: &str) -> Option<DreamJobRow> {
    state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .get_dream_job(&AgentId::parse(agent_id).expect("id"))
        .expect("job")
}

fn global_fact_count(state: &RuntimeApiState, agent_id: &str) -> usize {
    state
        .sqlite_store()
        .expect("store")
        .lock()
        .expect("lock")
        .list_all_memory_facts(&AgentId::parse(agent_id).expect("id"))
        .expect("facts")
        .len()
}

#[tokio::test]
async fn enqueued_dream_waits_for_the_debounce_then_runs_once() {
    let dir = data_dir("debounce");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock);
    let mut sub = Box::pin(state.event_bus().subscribe());

    enqueue_dream_for_agent(&state, &agent_id);
    let pending = job(&state, &agent_id).expect("pending job");
    assert_eq!(pending.status, DreamJobStatus::Pending);
    let next_due = run_due_dream_jobs_blocking(&state);
    assert_eq!(
        next_due,
        Some(pending.due_at_ms),
        "not due yet: nothing ran"
    );
    assert_eq!(global_fact_count(&state, &agent_id), 0);

    clock.advance(Duration::from_secs(31));
    assert_eq!(
        run_due_dream_jobs_blocking(&state),
        None,
        "job done and removed"
    );
    assert!(job(&state, &agent_id).is_none());
    assert_eq!(
        global_fact_count(&state, &agent_id),
        2,
        "one stub fact per row"
    );

    let mut states = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(150), sub.as_mut().next()).await
    {
        if let RuntimeEvent::AgentStatus(status) = event {
            states.push(status.state);
        }
    }
    assert_eq!(states, vec![AgentState::Dreaming, AgentState::Idle]);
}

#[test]
fn pending_job_survives_a_restart() {
    let dir = data_dir("restart");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let before = state(&dir.path, &clock);
    enqueue_dream_for_agent(&before, &agent_id);
    drop(before);

    let after = state(&dir.path, &clock);
    clock.advance(Duration::from_secs(60));
    run_due_dream_jobs_blocking(&after);
    assert_eq!(global_fact_count(&after, &agent_id), 2);
    assert!(job(&after, &agent_id).is_none());
}

#[test]
fn failed_dream_backs_off_and_keeps_its_cursor() {
    let dir = data_dir("backoff");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock)
        .with_openai_compat_config(OpenAiCompatConfig::new("http://127.0.0.1:1/v1", "bad"));
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    run_due_dream_jobs_blocking(&state);

    let failed = job(&state, &agent_id).expect("job kept");
    assert_eq!(failed.status, DreamJobStatus::Pending);
    assert_eq!(failed.attempts, 1);
    assert_eq!(failed.last_error_code.as_deref(), Some("upstream"));
    assert_eq!(
        failed.due_at_ms,
        unix_millis(clock.now()) + 60_000,
        "first retry after the base backoff"
    );
    assert_eq!(global_fact_count(&state, &agent_id), 0);
}

#[test]
fn running_jobs_left_by_a_crash_are_reset() {
    let dir = data_dir("reset");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock);
    enqueue_dream_for_agent(&state, &agent_id);
    let store = state.sqlite_store().expect("store");
    let agent = AgentId::parse(&agent_id).expect("id");
    let claimed = store
        .lock()
        .expect("lock")
        .claim_dream_job(&agent)
        .expect("claim")
        .expect("claimed");
    drop(claimed);
    assert_eq!(
        job(&state, &agent_id).expect("job").status,
        DreamJobStatus::Running
    );
    assert_eq!(
        store
            .lock()
            .expect("lock")
            .reset_running_dream_jobs()
            .expect("reset"),
        1
    );
    assert_eq!(
        job(&state, &agent_id).expect("job").status,
        DreamJobStatus::Pending
    );
}

#[test]
fn busy_agent_job_stays_pending() {
    let dir = data_dir("busy");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock);
    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    let turn = state.agent_activity().begin_turn([agent_id.as_str()]);
    run_due_dream_jobs_blocking(&state);
    assert_eq!(
        job(&state, &agent_id).expect("job").status,
        DreamJobStatus::Pending
    );
    drop(turn);
    run_due_dream_jobs_blocking(&state);
    assert!(job(&state, &agent_id).is_none());
}

#[derive(Clone)]
struct SharedLog(Arc<std::sync::Mutex<Vec<u8>>>);

struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SharedLog {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LogWriter(self.0.clone())
    }
}

#[test]
fn dream_job_log_line_has_counts_but_never_memory_text() {
    let dir = data_dir("log");
    let agent_id = seed(&dir.path);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock);
    let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_target(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("debug"))
        .with_writer(SharedLog(buf.clone()))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    run_due_dream_jobs_blocking(&state);
    drop(guard);

    let log = String::from_utf8(buf.lock().expect("log").clone()).expect("utf8");
    let line = log
        .lines()
        .find(|line| line.contains("dream.job"))
        .unwrap_or_else(|| panic!("dream.job line missing: {log}"));
    assert!(line.contains(&format!("agent_id={agent_id}")), "{line}");
    assert!(line.contains("outcome=\"applied\""), "{line}");
    assert!(line.contains("ops_applied=2"), "{line}");
    assert!(
        !log.contains("durable-fact"),
        "logs must never carry memory or summary text"
    );
}

#[test]
fn nothing_to_do_runs_stay_out_of_info_logs() {
    let dir = data_dir("quiet");
    let store = SqliteStore::open(dir.path.join("store.sqlite")).expect("open");
    store.migrate().expect("migrate");
    let agent_id = store.create_agent("Quiet").expect("agent").id;
    drop(store);
    let clock = Arc::new(ManualClock::at_unix_secs(T0));
    let state = state(&dir.path, &clock);
    let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(SharedLog(buf.clone()))
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    enqueue_dream_for_agent(&state, &agent_id);
    clock.advance(Duration::from_secs(31));
    run_due_dream_jobs_blocking(&state);
    drop(guard);

    assert!(job(&state, &agent_id).is_none(), "clean job is removed");
    let log = String::from_utf8(buf.lock().expect("log").clone()).expect("utf8");
    assert!(
        !log.contains("dream.job"),
        "no-op dreams log at DEBUG only: {log}"
    );
}
