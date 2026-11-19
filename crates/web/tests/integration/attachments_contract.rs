//! Node harness over real attachment + souffle JS modules.

use std::path::PathBuf;
use std::process::Command;

fn run_node_harness(args: &[&str]) -> Result<std::process::Output, std::io::Error> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let harness = manifest.join("tests/attachments_contract_harness.mjs");
    Command::new("node")
        .arg(&harness)
        .args(args)
        .current_dir(&manifest)
        .output()
}

#[test]
fn node_attachments_harness_executes_production_js() {
    let output = match run_node_harness(&[]) {
        Ok(output) => output,
        Err(error) => {
            if error.kind() == std::io::ErrorKind::NotFound {
                eprintln!(
                    "SKIP node_attachments_harness_executes_production_js: `node` not found ({error}); install Node.js to run the attachments contract harness locally"
                );
                return;
            }
            panic!("failed to spawn node for attachments contract harness: {error}");
        }
    };
    if !output.status.success() {
        panic!(
            "attachments harness failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
