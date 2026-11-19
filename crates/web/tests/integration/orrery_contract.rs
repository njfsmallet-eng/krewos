//! Node harness over the real sky (`62_orrery.js`) and ring clock (`60_constellation.js`), fed
//! with server HTML: sigils and halos ride the rings the sky draws, through drags and view trips.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap, WhisperView};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;

fn field_html(n: usize) -> String {
    cosmos_html(&ShellBootstrap {
        view: CosmosView::Field,
        agents: (0..n)
            .map(|i| {
                let id = format!("agent-{i}");
                AgentListItem {
                    persona: Persona::derived_from_seed(&id),
                    name: format!("Agent {i}"),
                    title: format!("Title {i}"),
                    description: String::new(),
                    id,
                }
            })
            .collect(),
        circles: vec![CircleSummary {
            id: "c1".into(),
            title: "Council".into(),
            member_ids: vec!["agent-1".into(), "agent-2".into(), "agent-3".into()],
        }],
        whispers: vec![WhisperView {
            id: "w1".into(),
            from_agent_id: "agent-1".into(),
            to_agent_id: "agent-2".into(),
            body: "Secret".into(),
            created_at: "10.0Z".into(),
        }],
        ..Default::default()
    })
}

#[test]
fn node_orrery_harness_keeps_sigils_and_halos_on_their_rings() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for crew in [4, 40] {
        let child = Command::new("node")
            .arg(manifest.join("tests/orrery_harness.mjs"))
            .current_dir(&manifest)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("SKIP orrery harness: `node` not found ({error})");
                return;
            }
            Err(error) => panic!("failed to spawn node for the orrery harness: {error}"),
        };
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(field_html(crew).as_bytes())
            .expect("write html");
        let output = child.wait_with_output().expect("harness output");
        assert!(
            output.status.success(),
            "orrery harness failed for {crew} agents:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
