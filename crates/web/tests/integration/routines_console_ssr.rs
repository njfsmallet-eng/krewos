use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CircleSummary, CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::{Hue, Persona};
use krewos_web::routines::{
    RoutineItemView, RoutineRunView, RoutinesConsoleModel, UI_ROUTINES_PATH, routines_console_html,
};
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;

fn sample_bootstrap(view: CosmosView) -> ShellBootstrap {
    let agent = |id: &str, name: &str| AgentListItem {
        id: id.into(),
        name: name.into(),
        title: "Navigator".into(),
        description: "Guides the crew".into(),
        persona: Persona::derived_from_seed(id),
    };
    ShellBootstrap {
        view,
        agents: vec![agent("helios", "Helios"), agent("nyx", "Nyx")],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: "Bridge".into(),
            member_ids: vec!["helios".into(), "nyx".into()],
        }],
        ..Default::default()
    }
}

#[test]
fn cosmos_renders_routines_meridian_station_and_modal_dialog() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let html = cosmos_html(&bootstrap);

    assert!(
        html.contains("data-circles-routines"),
        "Meridian must include the Routines station button"
    );
    assert!(
        html.contains("data-routines-dialog"),
        "main.cosmos must include the Routines modal dialog"
    );
    assert!(
        html.contains(&format!("data-routines-ui-path=\"{UI_ROUTINES_PATH}\"")),
        "dialog must point to the /ui/routines fragment route"
    );
    assert!(
        !html.contains("data-routines-fullscreen")
            && !html.contains("data-routines-fullscreen-toggle")
            && !routines_console_html(
                &bootstrap,
                &RoutinesConsoleModel::from_bootstrap(&bootstrap)
            )
            .contains("⤢ Expand"),
        "Frameless Split Routines header must omit obsolete Expand/Restore fullscreen controls"
    );
    assert!(
        !html.contains("<span class=\"genesis__eyebrow\">Routines</span>")
            && !html.contains("Routines · Orbital Cadence"),
        "Routines header must omit the redundant uppercase 'Routines' eyebrow so agent pills align with Terminal"
    );
    let routines_only = routines_console_html(
        &bootstrap,
        &RoutinesConsoleModel::from_bootstrap(&bootstrap),
    );
    assert!(
        !routines_only.contains("data-routines-filter=\"\"")
            && !routines_only.contains("All Crew")
            && !routines_only.contains("data-routines-filter=\"circle:")
            && !routines_only.contains("◎ Bridge"),
        "Routines filter tabs must only list agents (no All Crew and no circles)"
    );
    assert!(
        !html.contains("data-routines-new-open")
            && !html.contains("+ New routine")
            && !html.contains("data-routines-input-target"),
        "Routines UI must not allow manual routine creation or target selection"
    );
    assert!(
        html.contains("data-routines-console"),
        "dialog must include the Routines console"
    );
    assert!(
        !html.contains("routines__bar")
            && !html.contains("No routines scheduled")
            && !html.contains("No routine selected")
            && !html.contains("Select a routine on the left"),
        "empty Routines state must remain minimalist without summary bar or placeholder instructions"
    );
    let routines_header_rule = APP_CSS
        .split(".routines__header {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".routines__header rule");
    let prompt_text_rule = APP_CSS
        .split(".routines__prompt-text {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".routines__prompt-text rule");
    assert!(
        routines_header_rule.contains("flex-wrap: nowrap;")
            && routines_header_rule.contains("height: 2.75rem;")
            && routines_header_rule.contains("padding: 0 0.75rem 0 0.85rem;")
            && routines_header_rule.contains("border-bottom: 1px solid var(--border-subtle);")
            && prompt_text_rule.contains("background: var(--bg-recessed);")
            && prompt_text_rule.contains("border: 1px solid var(--border-subtle);")
            && APP_CSS.contains(".routines__console .routines__close {\n  display: none;")
            && APP_CSS.contains("@media (max-width: 720px) {\n  .routines__console .routines__close {\n    display: grid;")
            && APP_CSS.contains(".routines__icon-btn--danger {\n  opacity: 0;\n  pointer-events: none;")
            && APP_CSS.contains(".routines__row:hover .routines__icon-btn--danger")
            && APP_CSS.contains(".routines__header-actions {\n  display: flex;")
            && APP_CSS.contains(".routines__inspector-head[hidden] {\n  display: none;")
            && !APP_CSS.contains("data-routines-fullscreen"),
        "routines CSS must align its 2.75rem header with Terminal, hide desktop × on Meridian consoles (preserving Diff), reveal row delete × only on hover/focus, and omit fullscreen rules"
    );
}

#[test]
fn routines_console_renders_items_run_history_and_inline_actions() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = RoutinesConsoleModel {
        filter_target: "agent:helios".into(),
        routines: vec![
            RoutineItemView {
                id: "rt_1".into(),
                title: "Morning Sentry Brief".into(),
                target_kind: "agent".into(),
                target_id: "helios".into(),
                target_label: "Helios".into(),
                target_hue: Hue::try_from(42).ok(),
                prompt: "Check cluster health and call stay_silent if nominal.".into(),
                skill_id: Some("cluster-check".into()),
                schedule_kind: "daily".into(),
                schedule_expr: "09:00".into(),
                schedule_label: "Daily at 09:00 UTC".into(),
                status: "active".into(),
                is_running: false,
                next_run_label: "2026-10-30 · 09:00 UTC".into(),
                last_run_label: "2026-10-29 · 09:00 UTC".into(),
                last_run_status: Some("silent".into()),
                last_error: None,
                consecutive_failures: 0,
            },
            RoutineItemView {
                id: "rt_2".into(),
                title: "Weekly Retro".into(),
                target_kind: "agent".into(),
                target_id: "helios".into(),
                target_label: "Helios".into(),
                target_hue: Hue::try_from(42).ok(),
                prompt: "Synthesize weekly wins.".into(),
                skill_id: None,
                schedule_kind: "weekly".into(),
                schedule_expr: "MON 09:00".into(),
                schedule_label: "Weekly on MON at 09:00 UTC".into(),
                status: "paused".into(),
                is_running: false,
                next_run_label: "Paused".into(),
                last_run_label: "Never".into(),
                last_run_status: None,
                last_error: None,
                consecutive_failures: 0,
            },
        ],
        selected_routine_id: Some("rt_1".into()),
        runs: vec![RoutineRunView {
            id: "run_1".into(),
            trigger_kind: "scheduled".into(),
            status: "silent".into(),
            started_label: "2026-10-29 · 09:00 UTC".into(),
            duration_label: "420 ms".into(),
            summary: Some("All pods healthy".into()),
        }],
        notice: None,
    };

    let html = routines_console_html(&bootstrap, &model);
    assert!(html.contains("Morning Sentry Brief"));
    assert!(html.contains("/cluster-check"));
    assert!(!html.contains("routines__bar") && !html.contains("2 routines"));
    assert!(html.contains("All pods healthy"));
    assert!(html.contains("data-routine-outcome=\"silent\""));
    assert!(
        !html.contains("Instruction prompt")
            && !html.contains("Optional Skill")
            && !html.contains("Quick Cadence Presets")
            && !html.contains("Wake Prompt")
            && !html.contains("Save routine")
            && html.contains("data-inscription=\"Save\""),
        "inspector and edit form labels must stay concise without verbose helper text"
    );

    let mut model_no_runs = model.clone();
    model_no_runs.runs.clear();
    let html_no_runs = routines_console_html(&bootstrap, &model_no_runs);
    assert!(
        !html_no_runs.contains("Recent executions")
            && !html_no_runs.contains("No executions recorded"),
        "empty run history must not render a section header or placeholder sentence"
    );
    assert!(
        html.contains("data-routines-run=\"rt_1\"")
            && html.contains("data-routines-toggle=\"rt_1\"")
            && html.contains("data-routines-edit=\"rt_1\"")
            && html.contains("data-routines-delete-ask")
            && html.contains("data-routines-delete-confirm")
            && !html.contains("routines__inspector-actions")
            && !html.contains("▶ Run now")
            && !html.contains("routines__target-badge")
            && html.contains("Daily at 09:00 UTC · Next: 2026-10-30 · 09:00 UTC")
            && !html.contains("Helios · Daily at 09:00 UTC"),
        "inline row actions must be rendered only in the left list without duplicating actions or agent badges in the inspector"
    );

    let pending_rule = APP_CSS
        .split(".routines__console[data-pending] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("routines pending rule");
    assert!(
        !pending_rule.contains("opacity:"),
        "routines pending state must never lower panel opacity: {pending_rule}"
    );

    let modal_bg_hide_rule = APP_CSS
        .split(".cosmos[data-cosmos]:has(.genesis__dialog:modal, .genesis[open] .genesis__dialog[open]) :is(.stream, .souffle, .constellation) {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("modal background hide rule for stream, souffle, and constellation");
    assert!(
        modal_bg_hide_rule.contains("opacity: 0;")
            && modal_bg_hide_rule.contains("visibility: hidden;")
            && modal_bg_hide_rule.contains("animation: none;"),
        "open tool/genesis modals must suppress stream/souffle entry animations so switching agent tabs never flashes conversation text: {modal_bg_hide_rule}"
    );

    let rt_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "94_routines.js")
        .map(|(_, src)| *src)
        .expect("94_routines.js module");
    assert!(
        !rt_js.contains("consoleEl.replaceWith(next)")
            && rt_js.contains("copyAttributes(next, consoleEl)")
            && rt_js.contains("consoleEl.replaceChildren(")
            && rt_js.contains("switchCosmosToAgent(preferredAgent)")
            && rt_js.contains("switchCosmosToAgent(nextAgent)")
            && !rt_js.contains("setRoutinesFullscreen(")
            && rt_js.contains("syncOrbitPause"),
        "94_routines.js must patch consoleEl in place, sync 1:1 Cosmos view on open/agent switch, omit obsolete fullscreen toggle, and sync orbit pause"
    );
}
