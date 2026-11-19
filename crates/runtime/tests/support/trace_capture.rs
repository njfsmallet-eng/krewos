//! Process-wide fan-out tracing subscriber for integration tests that assert on `tracing` output.
//!
//! Installing a single global subscriber once via [`Once`] avoids `SetGlobalDefaultError` and
//! prevents thread-local `DefaultGuard` drops from invalidating `tracing-core`'s callsite cache
//! while other tests are running on worker threads.

use std::io::Write;
use std::sync::{Arc, LazyLock, Mutex, Once};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

type TraceSink = Arc<Mutex<Vec<u8>>>;

static SINKS: LazyLock<Mutex<Vec<TraceSink>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static INIT: Once = Once::new();

#[derive(Clone, Copy)]
struct FanoutMakeWriter;

struct FanoutWriter;

impl Write for FanoutWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
        for sink in sinks.iter() {
            sink.lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for FanoutMakeWriter {
    type Writer = FanoutWriter;

    fn make_writer(&'a self) -> Self::Writer {
        FanoutWriter
    }
}

pub struct TraceCaptureGuard {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl TraceCaptureGuard {
    pub fn buf(&self) -> Arc<Mutex<Vec<u8>>> {
        self.buf.clone()
    }
}

impl Drop for TraceCaptureGuard {
    fn drop(&mut self) {
        let mut sinks = SINKS.lock().unwrap_or_else(|e| e.into_inner());
        sinks.retain(|s| !Arc::ptr_eq(s, &self.buf));
    }
}

pub fn subscribe() -> TraceCaptureGuard {
    INIT.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_target(false)
            .with_env_filter(EnvFilter::new("krewos_runtime=debug,info"))
            .with_writer(FanoutMakeWriter)
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
    });
    let buf = Arc::new(Mutex::new(Vec::new()));
    SINKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(buf.clone());
    TraceCaptureGuard { buf }
}
