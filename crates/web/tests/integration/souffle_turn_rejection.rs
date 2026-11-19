//! Composer turn refusal: SSR wiring and Node VM contract harness over served JS.

use std::path::PathBuf;
use std::process::Command;

use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap, UiNotice};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;

const DISK_75_COMPOSER_SOUFFLE: &str = include_str!("../../src/js/75_composer_souffle.js");
const DISK_80_SOUFFLE: &str = include_str!("../../src/js/80_souffle.js");

fn attr_of<'a>(html: &'a str, marker: &str, attr: &str) -> &'a str {
    let at = html
        .find(marker)
        .unwrap_or_else(|| panic!("{marker} in {html}"));
    let start = html[..at].rfind('<').expect("tag start");
    let end = start + html[start..].find('>').expect("tag end");
    let tag = &html[start..end];
    let key = format!("{attr}=\"");
    let from = tag.find(&key).unwrap_or_else(|| panic!("{attr} in {tag}")) + key.len();
    let len = tag[from..].find('"').expect("closing quote");
    &tag[from..from + len]
}

fn circle_crew() -> ShellBootstrap {
    ShellBootstrap {
        view: CosmosView::Circle("t1".into()),
        agents: vec![
            AgentListItem {
                id: "nova".into(),
                name: "Nova".into(),
                title: String::new(),
                description: String::new(),
                persona: Persona::derived_from_seed("nova"),
            },
            AgentListItem {
                id: "rook".into(),
                name: "Rook".into(),
                title: String::new(),
                description: String::new(),
                persona: Persona::derived_from_seed("rook"),
            },
        ],
        ..Default::default()
    }
}

fn bundled_js_module(name: &str) -> &'static str {
    SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, src)| *src)
        .unwrap_or_else(|| panic!("bundle missing {name}"))
}

#[test]
fn turn_in_progress_notice_renders_exact_message() {
    let mut bootstrap = circle_crew();
    bootstrap.notice = Some(UiNotice::TurnInProgress);
    let html = cosmos_html(&bootstrap);
    assert!(html.contains(UiNotice::TurnInProgress.message()));
    assert!(!html.contains(UiNotice::TurnRejected.message()));
}

#[test]
fn composer_publishes_turn_in_progress_rejection_href() {
    let html = cosmos_html(&circle_crew());
    assert_eq!(
        attr_of(&html, "data-souffle", "data-ui-turn-in-progress-href"),
        "/?circle=t1&amp;error=turn-in-progress"
    );
}

#[test]
fn missing_byok_notice_names_the_missing_key_not_a_retry() {
    let mut bootstrap = circle_crew();
    bootstrap.notice = Some(UiNotice::MissingByok);
    let html = cosmos_html(&bootstrap);
    assert!(html.contains(UiNotice::MissingByok.message()));
    assert!(
        UiNotice::MissingByok
            .message()
            .contains("KREWOS_LLM_API_KEY")
    );
    assert_eq!(
        UiNotice::from_code("missing-byok"),
        Some(UiNotice::MissingByok)
    );
}

#[test]
fn composer_publishes_missing_byok_rejection_href() {
    let html = cosmos_html(&circle_crew());
    assert_eq!(
        attr_of(&html, "data-souffle", "data-ui-missing-byok-href"),
        "/?circle=t1&amp;error=missing-byok"
    );
}

#[test]
fn served_bundle_includes_disk_composer_souffle_js_modules() {
    assert_eq!(
        bundled_js_module("75_composer_souffle.js"),
        DISK_75_COMPOSER_SOUFFLE
    );
    assert_eq!(bundled_js_module("80_souffle.js"), DISK_80_SOUFFLE);
}

#[test]
fn node_harness_executes_production_js_with_mutation_guards() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let harness = manifest.join("tests/souffle_send_contract_harness.mjs");
    let output = match Command::new("node")
        .arg(&harness)
        .current_dir(&manifest)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if std::env::var_os("CI").is_some() {
                panic!(
                    "node is required in CI for souffle_send_contract_harness.mjs (install via actions/setup-node): {error}"
                );
            }
            eprintln!(
                "SKIP node_harness_executes_production_js_with_mutation_guards: `node` not found ({error}); install Node.js to run the souffle contract harness locally"
            );
            return;
        }
        Err(error) => panic!("failed to spawn node for souffle contract harness: {error}"),
    };
    assert!(
        output.status.success(),
        "node harness failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
