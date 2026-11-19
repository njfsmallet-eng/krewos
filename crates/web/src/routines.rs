//! Routines console: SSR view (`<dialog data-routines-dialog>`) and `/ui/routines` HTML fragment.
//!
//! Styled as a two-pane Obsidian Glass Console in the spirit of Workspace:
//! - Left pane: at-a-glance list of scheduled routines with status dots, cadence labels, next/last
//!   run readouts, and 1-click inline actions (`Run now`, `Pause/Resume`, `Edit`, `Delete`).
//! - Right pane: routine inspector with recent execution history (`completed`, `silent`, `failed`)
//!   and the Create / Edit routine form with 1-click schedule presets.

use leptos::prelude::*;

use crate::bootstrap::{ShellBootstrap, query_escape};
use crate::cosmos::StoreInstant;
use crate::meridian::inscription;
use crate::persona::Hue;
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Fragment route returning `.routines__console`.
pub const UI_ROUTINES_PATH: &str = "/ui/routines";

/// JSON API base path for routines.
pub const ROUTINES_API_PATH: &str = "/api/routines";

/// Format a Unix epoch milliseconds timestamp as `"YYYY-MM-DD · HH:MM UTC"`.
pub fn format_routine_timestamp_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let secs = ms.div_euclid(1000);
    let stamped = format!("{secs}.0Z");
    StoreInstant::parse(&stamped)
        .map(StoreInstant::stamp)
        .unwrap_or_default()
}

/// Format a run duration between `started_at_ms` and `finished_at_ms`.
pub fn format_routine_duration_ms(started_at_ms: i64, finished_at_ms: Option<i64>) -> String {
    let Some(fin) = finished_at_ms else {
        return "running…".to_string();
    };
    let delta_ms = fin.saturating_sub(started_at_ms).max(0);
    if delta_ms < 1000 {
        format!("{delta_ms} ms")
    } else if delta_ms < 60_000 {
        format!("{:.1} s", (delta_ms as f64) / 1000.0)
    } else {
        let mins = delta_ms / 60_000;
        let secs = (delta_ms % 60_000) / 1000;
        format!("{mins}m {secs:02}s")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutineItemView {
    pub id: String,
    pub title: String,
    pub target_kind: String,
    pub target_id: String,
    pub target_label: String,
    pub target_hue: Option<Hue>,
    pub prompt: String,
    pub skill_id: Option<String>,
    pub schedule_kind: String,
    pub schedule_expr: String,
    pub schedule_label: String,
    pub status: String,
    pub is_running: bool,
    pub next_run_label: String,
    pub last_run_label: String,
    pub last_run_status: Option<String>,
    pub last_error: Option<String>,
    pub consecutive_failures: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutineRunView {
    pub id: String,
    pub trigger_kind: String,
    pub status: String,
    pub started_label: String,
    pub duration_label: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoutinesConsoleModel {
    /// Selected agent filter (`"agent:<id>"`).
    pub filter_target: String,
    pub routines: Vec<RoutineItemView>,
    pub selected_routine_id: Option<String>,
    pub runs: Vec<RoutineRunView>,
    pub notice: Option<String>,
}

impl RoutinesConsoleModel {
    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let selected_agent_id = bootstrap.resolve_console_agent_id(None);
        let filter_target = if selected_agent_id.is_empty() {
            String::new()
        } else {
            format!("agent:{selected_agent_id}")
        };
        Self {
            filter_target,
            ..Self::default()
        }
    }
}

pub fn routine_item_api_path(routine_id: &str) -> String {
    format!("{ROUTINES_API_PATH}/{}", query_escape(routine_id))
}

fn render_routine_row(
    item: &RoutineItemView,
    is_selected: bool,
    is_template: bool,
) -> impl IntoView + use<> {
    let visual_status = if item.is_running {
        "running".to_string()
    } else {
        item.status.clone()
    };
    let dot_status = visual_status.clone();
    let status_badge_label = match visual_status.as_str() {
        "running" => "Running",
        "active" => "Active",
        "paused" => "Paused",
        "parked" => "Parked",
        "completed" => "Completed",
        _ => "Active",
    };
    let is_active = item.status == "active";
    let toggle_glyph = if is_active { "⏸" } else { "↻" };
    let toggle_label = if is_active {
        format!("Pause {}", item.title)
    } else {
        format!("Resume {}", item.title)
    };
    let target_style = item
        .target_hue
        .map(|h| format!("--sigil-hue:{};", h.get()))
        .unwrap_or_default();
    let skill_badge = item.skill_id.as_ref().map(|s| format!("/{s}"));
    let last_outcome_badge = item.last_run_status.clone().map(|st| {
        let label = match st.as_str() {
            "completed" => "replied",
            "silent" => "silent",
            "failed" => "failed",
            "running" => "running",
            _ => "run",
        };
        view! {
            <span class="routines__outcome-pill" data-routine-outcome=st>
                {label}
            </span>
        }
    });

    view! {
        <li
            class="routines__row"
            data-routines-row
            data-routine-id=item.id.clone()
            data-routine-status=visual_status
            style=target_style
            hidden=is_template
        >
            <button
                type="button"
                class="routines__entry"
                data-routines-select=item.id.clone()
                data-chosen=is_selected.then_some("")
            >
                <span
                    class="routines__status-dot"
                    data-routine-status=dot_status
                    title=status_badge_label
                    aria-hidden="true"
                ></span>
                <span class="routines__entry-main">
                    <span class="routines__entry-top">
                        <span class="routines__entry-title">{item.title.clone()}</span>
                        {skill_badge.map(|badge| view! {
                            <span class="routines__skill-badge">{badge}</span>
                        })}
                    </span>
                    <span class="routines__entry-meta">
                        <span>{item.schedule_label.clone()}</span>
                        <span aria-hidden="true">" · "</span>
                        <span>{format!("Next: {}", item.next_run_label)}</span>
                        {last_outcome_badge}
                    </span>
                </span>
            </button>
            <div class="routines__row-actions">
                <button
                    type="button"
                    class="routines__icon-btn routines__icon-btn--run"
                    data-routines-run=item.id.clone()
                    title="Run now"
                    aria-label=format!("Run {} now", item.title)
                >
                    "▶"
                </button>
                <button
                    type="button"
                    class="routines__icon-btn"
                    data-routines-toggle=item.id.clone()
                    title=toggle_label.clone()
                    aria-label=toggle_label
                >
                    {toggle_glyph}
                </button>
                <button
                    type="button"
                    class="routines__icon-btn"
                    data-routines-edit=item.id.clone()
                    data-routine-title=item.title.clone()
                    data-routine-schedule-kind=item.schedule_kind.clone()
                    data-routine-schedule-expr=item.schedule_expr.clone()
                    data-routine-skill=item.skill_id.clone().unwrap_or_default()
                    data-routine-prompt=item.prompt.clone()
                    title="Edit routine"
                    aria-label=format!("Edit {}", item.title)
                >
                    "✎"
                </button>
                <button
                    type="button"
                    class="routines__icon-btn routines__icon-btn--danger"
                    data-routines-delete-ask
                    title="Delete routine"
                    aria-label=format!("Delete {}", item.title)
                >
                    "×"
                </button>
                <span class="routines__delete-confirm" data-routines-delete-confirm hidden>
                    <button
                        type="button"
                        class="routines__confirm-yes"
                        data-routines-delete-yes=item.id.clone()
                    >
                        {inscription("Delete".to_string())}
                    </button>
                    <button
                        type="button"
                        class="routines__confirm-keep"
                        data-routines-delete-keep
                    >
                        {inscription("Keep".to_string())}
                    </button>
                </span>
            </div>
        </li>
    }
}

fn render_run_row(run: &RoutineRunView, is_template: bool) -> impl IntoView + use<> {
    let outcome_label = match run.status.as_str() {
        "completed" => "Replied",
        "silent" => "Silent",
        "failed" => "Failed",
        "running" => "Running",
        _ => "Run",
    };
    let trigger_label = if run.trigger_kind == "manual" {
        "manual"
    } else {
        "scheduled"
    };
    let summary_text = run.summary.clone().unwrap_or_default();
    let has_summary = !summary_text.is_empty();

    view! {
        <li
            class="routines__run-row"
            data-routines-run-row
            data-routine-outcome=run.status.clone()
            hidden=is_template
        >
            <div class="routines__run-head">
                <span class="routines__outcome-pill" data-routine-outcome=run.status.clone()>
                    {outcome_label}
                </span>
                <span class="routines__run-trigger">{trigger_label}</span>
                <span class="routines__run-time">{run.started_label.clone()}</span>
                <span class="routines__run-duration">{run.duration_label.clone()}</span>
            </div>
            {has_summary.then(|| view! {
                <p class="routines__run-summary">{summary_text}</p>
            })}
        </li>
    }
}

/// `.routines__console`: rendered both inside `<dialog data-routines-dialog>` on initial SSR and
/// returned by `GET /ui/routines`.
pub fn routines_console(
    bootstrap: &ShellBootstrap,
    model: &RoutinesConsoleModel,
) -> impl IntoView + use<> {
    let selected_item = model
        .selected_routine_id
        .as_deref()
        .and_then(|id| model.routines.iter().find(|r| r.id == id))
        .or_else(|| model.routines.first());
    let selected_id = selected_item.map(|r| r.id.clone()).unwrap_or_default();

    let requested_agent_id = model
        .filter_target
        .strip_prefix("agent:")
        .unwrap_or(model.filter_target.as_str())
        .trim();
    let active_agent = bootstrap.resolve_active_agent(requested_agent_id);
    let active_filter = active_agent
        .map(|a| format!("agent:{}", a.id))
        .unwrap_or_else(|| model.filter_target.clone());

    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .or_else(|| {
            selected_item
                .and_then(|r| r.target_hue)
                .map(|h| format!("--sigil-hue:{};", h.get()))
        })
        .unwrap_or_default();

    let agent_pills = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let filter_val = format!("agent:{}", agent.id);
            let chosen = active_filter == filter_val;
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if chosen { "true" } else { "false" }
                    class="routines__filter-pill"
                    data-routines-filter=filter_val
                    data-routines-agent=agent.id.clone()
                    data-chosen=chosen.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="routines__target-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let active_count = model
        .routines
        .iter()
        .filter(|r| r.status == "active")
        .count();
    let running_count = model.routines.iter().filter(|r| r.is_running).count();
    let meridian_state = if running_count > 0 || bootstrap.running_routines_count > 0 {
        "busy"
    } else if active_count > 0
        || (model.routines.is_empty() && bootstrap.active_routines_count > 0)
        || (!active_filter.is_empty() && bootstrap.active_routines_count > 0)
    {
        "scheduled"
    } else {
        ""
    };
    let meridian_hue = model
        .routines
        .iter()
        .find(|r| r.is_running)
        .or_else(|| model.routines.iter().find(|r| r.status == "active"))
        .and_then(|r| r.target_hue)
        .or(bootstrap.routines_hue)
        .map(|h| h.get().to_string())
        .unwrap_or_default();

    let rows = model
        .routines
        .iter()
        .map(|item| render_routine_row(item, item.id == selected_id, false))
        .collect_view();

    let template_item = RoutineItemView {
        id: "rt_template".to_string(),
        title: "Template".to_string(),
        target_kind: "agent".to_string(),
        target_id: "helios".to_string(),
        target_label: "Helios".to_string(),
        target_hue: Hue::try_from(42).ok(),
        prompt: "Template".to_string(),
        skill_id: None,
        schedule_kind: "daily".to_string(),
        schedule_expr: "09:00".to_string(),
        schedule_label: "Daily at 09:00 UTC".to_string(),
        status: "active".to_string(),
        is_running: false,
        next_run_label: "—".to_string(),
        last_run_label: "Never".to_string(),
        last_run_status: Some("completed".to_string()),
        last_error: None,
        consecutive_failures: 0,
    };
    let template_row = render_routine_row(&template_item, false, true);

    let template_run = RoutineRunView {
        id: "run_template".to_string(),
        trigger_kind: "scheduled".to_string(),
        status: "completed".to_string(),
        started_label: "—".to_string(),
        duration_label: "0 ms".to_string(),
        summary: None,
    };
    let template_run_row = render_run_row(&template_run, true);
    let run_rows = model
        .runs
        .iter()
        .map(|run| render_run_row(run, false))
        .collect_view();
    let has_runs = !model.runs.is_empty();

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    let has_selected = selected_item.is_some();
    let inspector_title = selected_item.map(|r| r.title.clone()).unwrap_or_default();
    let inspector_meta = selected_item
        .map(|r| format!("{} · Next: {}", r.schedule_label, r.next_run_label))
        .unwrap_or_default();
    let selected_prompt = selected_item.map(|r| r.prompt.clone()).unwrap_or_default();
    let selected_skill = selected_item
        .and_then(|r| r.skill_id.clone())
        .map(|s| format!("/{s}"));
    let selected_error = selected_item.and_then(|r| r.last_error.clone());

    let presets = [
        ("Every 15m", "interval", "15m"),
        ("Every 1h", "interval", "1h"),
        ("Every 6h", "interval", "6h"),
        ("Daily 09:00", "daily", "09:00"),
        ("Mon 09:00", "weekly", "MON 09:00"),
        ("Weekdays 09:00", "cron", "0 9 * * 1-5"),
    ]
    .into_iter()
    .map(|(label, kind, expr)| {
        view! {
            <button
                type="button"
                class="routines__preset-pill"
                data-routines-preset-kind=kind
                data-routines-preset-expr=expr
            >
                {inscription(label.to_string())}
            </button>
        }
    })
    .collect_view();

    view! {
        <div
            class="genesis__console routines__console"
            data-routines-console
            data-routines-filter=active_filter
            data-routines-selected=selected_id.clone()
            data-routines-api-path=ROUTINES_API_PATH
            data-routines-meridian-state=(!meridian_state.is_empty()).then_some(meridian_state)
            data-routines-meridian-hue=(!meridian_hue.is_empty()).then_some(meridian_hue)
            style=console_style
        >
            <header class="genesis__header routines__header">
                <div class="routines__title-group">
                    <span class="genesis__eyebrow">"Routines"</span>
                    <div class="routines__filters" role="tablist" aria-label="Agent routines">
                        {agent_pills}
                    </div>
                </div>
                <div class="routines__header-actions">
                    <button
                        type="button"
                        class="routines__action console-fs-btn"
                        data-routines-fullscreen-toggle
                        aria-pressed="false"
                        title="Toggle fullscreen routines"
                        aria-label="Toggle fullscreen routines"
                    >
                        <span class="console-fs-expand">{inscription("⤢ Expand".to_string())}</span>
                        <span class="console-fs-restore">{inscription("⤡ Restore".to_string())}</span>
                    </button>
                    <button
                        type="button"
                        class="genesis__close routines__close"
                        data-routines-close
                        aria-label="Close routines"
                    >
                        "×"
                    </button>
                </div>
            </header>

            <p
                class="routines__notice"
                role="alert"
                data-routines-notice
                hidden=!has_notice
            >
                {notice_text}
            </p>

            <div class="routines__panes">
                <section
                    class="routines__list-pane"
                    data-routines-list-pane
                    aria-label="Scheduled routines"
                >
                    <ul class="routines__list" role="list">
                        {rows}
                        {template_row}
                    </ul>
                </section>

                <section
                    class="routines__detail-pane"
                    data-routines-detail-pane
                    aria-label="Routine inspector and editor"
                >
                    <div class="routines__inspector" data-routines-inspector>
                        <header class="routines__inspector-head" hidden=!has_selected>
                            <div class="routines__inspector-titles">
                                <h3 class="routines__inspector-name">{inspector_title}</h3>
                                {(!inspector_meta.is_empty()).then(|| view! {
                                    <p class="routines__inspector-meta">{inspector_meta}</p>
                                })}
                            </div>
                        </header>

                        <div class="routines__inspector-body">
                            {if !has_selected {
                                ().into_any()
                            } else {
                                view! {
                                    <div class="routines__prompt-card">
                                        <div class="routines__prompt-head">
                                            <span class="routines__section-label">"Prompt"</span>
                                            {selected_skill.map(|s| view! {
                                                <span class="routines__skill-badge">{s}</span>
                                            })}
                                        </div>
                                        <pre class="routines__prompt-text"><code>{selected_prompt}</code></pre>
                                        {selected_error.map(|err| view! {
                                            <p class="routines__error-banner">{format!("Last error: {err}")}</p>
                                        })}
                                    </div>
                                    {has_runs.then(|| view! {
                                        <div class="routines__history">
                                            <h4 class="routines__section-label">"Recent executions"</h4>
                                        </div>
                                    })}
                                }.into_any()
                            }}
                            <ul class="routines__runs" role="list" hidden=!has_selected>
                                {run_rows}
                                {template_run_row}
                            </ul>
                        </div>
                    </div>

                    <form
                        class="routines__form"
                        data-routines-form
                        hidden
                    >
                        <input type="hidden" name="routine_id" value="" data-routines-form-id/>
                        <div class="routines__form-body">
                            <div class="routines__field-row">
                                <label class="routines__field">
                                    <span class="routines__field-label">"Title"</span>
                                    <input
                                        type="text"
                                        name="title"
                                        class="routines__input"
                                        data-routines-input-title
                                        maxlength="120"
                                        required
                                        autocomplete="off"
                                    />
                                </label>
                                <label class="routines__field">
                                    <span class="routines__field-label">"Skill"</span>
                                    <input
                                        type="text"
                                        name="skill_id"
                                        class="routines__input"
                                        data-routines-input-skill
                                        maxlength="64"
                                        autocomplete="off"
                                    />
                                </label>
                            </div>

                            <div class="routines__field">
                                <span class="routines__field-label">"Presets"</span>
                                <div class="routines__presets">
                                    {presets}
                                </div>
                            </div>

                            <div class="routines__field-row">
                                <label class="routines__field">
                                    <span class="routines__field-label">"Schedule"</span>
                                    <select
                                        name="schedule_kind"
                                        class="routines__select"
                                        data-routines-input-schedule-kind
                                    >
                                        <option value="daily">"Daily"</option>
                                        <option value="interval">"Interval"</option>
                                        <option value="weekly">"Weekly"</option>
                                        <option value="cron">"Cron"</option>
                                        <option value="once">"Once"</option>
                                    </select>
                                </label>
                                <label class="routines__field">
                                    <span class="routines__field-label">"Expression (UTC)"</span>
                                    <input
                                        type="text"
                                        name="schedule_expr"
                                        class="routines__input"
                                        data-routines-input-schedule-expr
                                        value="09:00"
                                        maxlength="128"
                                        required
                                        autocomplete="off"
                                    />
                                </label>
                            </div>

                            <label class="routines__field">
                                <span class="routines__field-label">"Prompt"</span>
                                <textarea
                                    name="prompt"
                                    rows="4"
                                    class="routines__textarea"
                                    data-routines-input-prompt
                                    maxlength="8000"
                                    required
                                ></textarea>
                            </label>
                        </div>

                        <footer class="routines__form-footer">
                            <button type="submit" class="routines__action routines__action--primary">
                                {inscription("Save".to_string())}
                            </button>
                            <button
                                type="button"
                                class="routines__action"
                                data-routines-form-cancel
                            >
                                {inscription("Cancel".to_string())}
                            </button>
                        </footer>
                    </form>
                </section>
            </div>
        </div>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn routines_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = RoutinesConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog routines__dialog"
            data-routines-dialog
            data-routines-ui-path=UI_ROUTINES_PATH
            data-routines-fullscreen="false"
            aria-label="Routines console"
        >
            {routines_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/routines`.
pub fn routines_console_html(bootstrap: &ShellBootstrap, model: &RoutinesConsoleModel) -> String {
    ssr_render_to_html(|| routines_console(bootstrap, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_timestamps_and_durations_format_cleanly() {
        assert_eq!(
            format_routine_timestamp_ms(1_790_880_853_000),
            "2026-10-01 · 18:54 UTC"
        );
        assert_eq!(format_routine_timestamp_ms(0), "");
        assert_eq!(format_routine_duration_ms(1000, Some(1450)), "450 ms");
        assert_eq!(format_routine_duration_ms(1000, Some(3500)), "2.5 s");
        assert_eq!(format_routine_duration_ms(1000, Some(126_000)), "2m 05s");
        assert_eq!(format_routine_duration_ms(1000, None), "running…");
    }

    #[test]
    fn routine_duration_and_timestamp_extreme_bounds_never_overflow() {
        assert_eq!(format_routine_duration_ms(1, Some(i64::MIN)), "0 ms");
        assert_eq!(format_routine_duration_ms(i64::MAX, Some(i64::MIN)), "0 ms");
        assert!(!format_routine_duration_ms(i64::MIN, Some(0)).is_empty());
        assert_eq!(format_routine_timestamp_ms(i64::MAX), "");
        assert_eq!(format_routine_timestamp_ms(i64::MIN), "");
    }
}
