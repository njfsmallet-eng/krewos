//! Node harness over the real stream module: pin, previews, in-place refreshes and live lines.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn node_stream_harness_executes_production_js() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = match Command::new("node")
        .arg(manifest.join("tests/stream_harness.mjs"))
        .current_dir(&manifest)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "SKIP node_stream_harness_executes_production_js: `node` not found ({error}); install Node.js to run the stream harness locally"
            );
            return;
        }
        Err(error) => panic!("failed to spawn node for stream harness: {error}"),
    };
    assert!(
        output.status.success(),
        "stream harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
