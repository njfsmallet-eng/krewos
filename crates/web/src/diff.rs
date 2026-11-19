//! Structured workspace diff cards (`workspace_edit_card`) and full-screen Obsidian Glass
//! diff viewer modal (`diff_dialog`, `diff_console`).
//!
//! All diff computation, intraline word highlighting, and unified/split table rendering happen
//! server-side in pure Rust; `98_diff.js` only loads `/ui/diff` fragments and toggles view/wrap/
//! context/gap state attributes.

use leptos::prelude::*;

use crate::bootstrap::{ShellBootstrap, WorkspaceEditPillView};
pub use crate::diff_engine::{
    DEFAULT_CONTEXT_LINES, DiffGap, DiffHunk, DiffLine, DiffLineKind, DiffSection, DiffSpan,
    DiffStatus, INLINE_DIFF_MAX_LINES, PipKind, SplitRow, StructuredDiff, compute_full_diff,
    compute_inline_diff, format_unified_text, parent_workspace_dir, parse_unified_fallback,
    proportional_stat_pips, split_display_path,
};
use crate::meridian::inscription;
use crate::permissions::workspace_revert_api_path;
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Server-rendered fragment path for the full-screen diff viewer modal.
pub const UI_DIFF_PATH: &str = "/ui/diff";

/// Full-screen diff viewer modal model loaded by `GET /ui/diff?agent=<id>&entry=<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DiffModalModel {
    pub entry_id: String,
    pub agent_id: String,
    pub path: String,
    pub operation: String,
    pub added_lines: u32,
    pub removed_lines: u32,
    pub after_rev: String,
    pub reversible: bool,
    pub reverted: bool,
    pub diff: Option<StructuredDiff>,
    pub error: Option<String>,
}

const CHEVRON_SVG: &str = r#"<svg class="workspace-edit-pill__chevron" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M6 3.5L10.5 8L6 12.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

const WORKSPACE_ICON_SVG: &str = r#"<svg class="diff-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M2.25 4.25A1.25 1.25 0 0 1 3.5 3h3.1c.36 0 .7.16.94.43l.71.82c.24.27.58.43.94.43h3.31a1.25 1.25 0 0 1 1.25 1.25v5.82A1.25 1.25 0 0 1 12.5 13h-9a1.25 1.25 0 0 1-1.25-1.25V4.25Z" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/></svg>"#;

const EXPAND_ICON_SVG: &str = r#"<svg class="diff-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M9.75 2.5h3.75v3.75M6.25 13.5H2.5V9.75M13.5 2.5L8.75 7.25M2.5 13.5l4.75-4.75" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

const CLOSE_ICON_SVG: &str = r#"<svg class="diff-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M4 4l8 8M12 4l-8 8" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>"#;

const FULLSCREEN_ICON_SVG: &str = r#"<svg class="diff-icon" viewBox="0 0 16 16" aria-hidden="true" focusable="false"><path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

fn operation_badge(operation: &str, reverted: bool) -> (&'static str, &'static str) {
    if reverted {
        ("Reverted", "diff-badge diff-badge--reverted")
    } else if operation == "created" {
        ("Created", "diff-badge diff-badge--created")
    } else {
        ("Modified", "diff-badge diff-badge--modified")
    }
}

fn render_stat_pips(added: u32, removed: u32) -> impl IntoView + use<> {
    let pips = proportional_stat_pips(added, removed);
    view! {
        <span class="diff-pips" aria-hidden="true">
            {pips
                .into_iter()
                .map(|pip| {
                    let cls = match pip {
                        PipKind::Added => "diff-pip diff-pip--add",
                        PipKind::Removed => "diff-pip diff-pip--del",
                        PipKind::Neutral => "diff-pip diff-pip--neutral",
                    };
                    view! { <span class=cls></span> }
                })
                .collect_view()}
        </span>
    }
}

fn render_diff_spans(spans: &[DiffSpan], kind: DiffLineKind) -> impl IntoView + use<> {
    let mark_class = match kind {
        DiffLineKind::Added => "diff-hl diff-hl--add",
        DiffLineKind::Removed => "diff-hl diff-hl--del",
        DiffLineKind::Context => "diff-hl",
    };
    let owned: Vec<DiffSpan> = spans.to_vec();
    owned
        .into_iter()
        .map(move |span| {
            if span.emphasized {
                view! { <mark class=mark_class>{span.text}</mark> }.into_any()
            } else {
                view! { <span>{span.text}</span> }.into_any()
            }
        })
        .collect_view()
}

fn format_line_no(n: Option<usize>) -> String {
    n.map_or_else(String::new, |v| v.to_string())
}

fn render_unified_row(line: &DiffLine, extra_class: &'static str) -> impl IntoView + use<> {
    let (row_cls, sign) = match line.kind {
        DiffLineKind::Added => ("diff-line diff-line--add", "+"),
        DiffLineKind::Removed => ("diff-line diff-line--del", "−"),
        DiffLineKind::Context => ("diff-line diff-line--ctx", " "),
    };
    let cls = if extra_class.is_empty() {
        row_cls.to_string()
    } else {
        format!("{row_cls} {extra_class}")
    };
    let old_no = format_line_no(line.old_line);
    let new_no = format_line_no(line.new_line);
    let content = render_diff_spans(&line.spans, line.kind);
    view! {
        <tr class=cls>
            <td class="diff-ln diff-ln--old" aria-hidden="true">{old_no}</td>
            <td class="diff-ln diff-ln--new" aria-hidden="true">{new_no}</td>
            <td class="diff-sign" aria-hidden="true">{sign}</td>
            <td class="diff-code"><code>{content}</code></td>
        </tr>
    }
}

fn render_split_cell(
    side: Option<&DiffLine>,
    is_right: bool,
) -> (String, &'static str, &'static str, AnyView) {
    match side {
        Some(line) => {
            let cell_cls = match line.kind {
                DiffLineKind::Added => "diff-split__cell diff-line--add",
                DiffLineKind::Removed => "diff-split__cell diff-line--del",
                DiffLineKind::Context => "diff-split__cell diff-line--ctx",
            };
            let sign = match line.kind {
                DiffLineKind::Added => "+",
                DiffLineKind::Removed => "−",
                DiffLineKind::Context => " ",
            };
            let ln = if is_right {
                format_line_no(line.new_line)
            } else {
                format_line_no(line.old_line)
            };
            let spans = render_diff_spans(&line.spans, line.kind).into_any();
            (ln, cell_cls, sign, spans)
        }
        None => (
            String::new(),
            "diff-split__cell diff-line--empty",
            "",
            ().into_any(),
        ),
    }
}

fn render_split_row(row: &SplitRow, extra_class: &'static str) -> impl IntoView + use<> {
    let (l_ln, l_cls, l_sign, l_spans) = render_split_cell(row.left.as_ref(), false);
    let (r_ln, r_cls, r_sign, r_spans) = render_split_cell(row.right.as_ref(), true);
    let tr_cls = if extra_class.is_empty() {
        "diff-split__row".to_string()
    } else {
        format!("diff-split__row {extra_class}")
    };
    view! {
        <tr class=tr_cls>
            <td class=format!("diff-ln diff-ln--old {l_cls}") aria-hidden="true">{l_ln}</td>
            <td class=format!("diff-code {l_cls}")>
                <span class="diff-split__sign" aria-hidden="true">{l_sign}</span>
                <code>{l_spans}</code>
            </td>
            <td class=format!("diff-ln diff-ln--new {r_cls}") aria-hidden="true">{r_ln}</td>
            <td class=format!("diff-code {r_cls}")>
                <span class="diff-split__sign" aria-hidden="true">{r_sign}</span>
                <code>{r_spans}</code>
            </td>
        </tr>
    }
}

fn gap_label(hidden_count: usize, expandable: bool) -> String {
    let noun = if hidden_count == 1 { "line" } else { "lines" };
    if expandable {
        format!("⋯ {hidden_count} unchanged {noun} · Expand ⋯")
    } else {
        format!("⋯ {hidden_count} unchanged {noun} ⋯")
    }
}

fn render_status_notice(status: DiffStatus) -> Option<AnyView> {
    let message = match status {
        DiffStatus::NoChanges => "No textual changes.",
        DiffStatus::UnavailableOversizedOrBinary => {
            "Diff unavailable: file exceeded 256 KiB snapshot limit or is binary."
        }
        DiffStatus::Diff | DiffStatus::Created => return None,
    };
    Some(
        view! {
            <p class="diff-empty-notice">{message}</p>
        }
        .into_any(),
    )
}

fn render_unified_table(diff: &StructuredDiff, expandable_gaps: bool) -> impl IntoView + use<> {
    if let Some(notice) = render_status_notice(diff.status) {
        return notice;
    }
    if diff.sections.is_empty() {
        return view! { <p class="diff-empty-notice">"Empty file."</p> }.into_any();
    }

    let sections = diff
        .sections
        .iter()
        .map(|section| match section {
            DiffSection::Gap(gap) => {
                let can_expand = expandable_gaps && !gap.lines.is_empty();
                let label = gap_label(gap.hidden_count, can_expand);
                let gap_group_id = gap.id.to_string();
                let gap_btn_id = gap.id.to_string();
                let gap_expand_id = gap.id.to_string();
                let gap_rows = if can_expand {
                    Some(
                        gap.lines
                            .iter()
                            .map(|line| render_unified_row(line, "diff-gap__line"))
                            .collect_view(),
                    )
                } else {
                    None
                };
                view! {
                    <tbody class="diff-gap" data-diff-gap-group=gap_group_id>
                        <tr class="diff-gap__sep">
                            <td colspan="4">
                                {if can_expand {
                                    view! {
                                        <button
                                            type="button"
                                            class="diff-gap__trigger"
                                            value=gap_btn_id
                                            data-diff-gap-expand=gap_expand_id
                                        >
                                            {label}
                                        </button>
                                    }
                                    .into_any()
                                } else {
                                    view! {
                                        <span class="diff-gap__label">{label}</span>
                                    }
                                    .into_any()
                                }}
                            </td>
                        </tr>
                        {gap_rows}
                    </tbody>
                }
                .into_any()
            }
            DiffSection::Hunk(hunk) => {
                let rows = hunk
                    .lines
                    .iter()
                    .map(|line| render_unified_row(line, ""))
                    .collect_view();
                view! {
                    <tbody class="diff-hunk">
                        {rows}
                    </tbody>
                }
                .into_any()
            }
        })
        .collect_view();

    view! {
        <table class="diff-table diff-table--unified" role="presentation">
            {sections}
        </table>
    }
    .into_any()
}

fn render_split_table(diff: &StructuredDiff) -> impl IntoView + use<> {
    if let Some(notice) = render_status_notice(diff.status) {
        return notice;
    }
    if diff.sections.is_empty() {
        return view! { <p class="diff-empty-notice">"Empty file."</p> }.into_any();
    }

    let left_col_label = if diff.status == DiffStatus::Created {
        "Before (New file)"
    } else {
        "Before"
    };
    let sections = diff
        .sections
        .iter()
        .map(|section| match section {
            DiffSection::Gap(gap) => {
                let can_expand = !gap.lines.is_empty();
                let label = gap_label(gap.hidden_count, can_expand);
                let gap_group_id = gap.id.to_string();
                let gap_btn_id = gap.id.to_string();
                let gap_expand_id = gap.id.to_string();
                let gap_rows = if can_expand {
                    Some(
                        gap.lines
                            .iter()
                            .map(|line| {
                                let split = SplitRow {
                                    left: Some(line.clone()),
                                    right: Some(line.clone()),
                                };
                                render_split_row(&split, "diff-gap__line")
                            })
                            .collect_view(),
                    )
                } else {
                    None
                };
                view! {
                    <tbody class="diff-gap" data-diff-gap-group=gap_group_id>
                        <tr class="diff-gap__sep">
                            <td colspan="4">
                                {if can_expand {
                                    view! {
                                        <button
                                            type="button"
                                            class="diff-gap__trigger"
                                            value=gap_btn_id
                                            data-diff-gap-expand=gap_expand_id
                                        >
                                            {label}
                                        </button>
                                    }
                                    .into_any()
                                } else {
                                    view! {
                                        <span class="diff-gap__label">{label}</span>
                                    }
                                    .into_any()
                                }}
                            </td>
                        </tr>
                        {gap_rows}
                    </tbody>
                }
                .into_any()
            }
            DiffSection::Hunk(hunk) => {
                let rows = hunk
                    .split_rows
                    .iter()
                    .map(|row| render_split_row(row, ""))
                    .collect_view();
                view! {
                    <tbody class="diff-hunk">
                        {rows}
                    </tbody>
                }
                .into_any()
            }
        })
        .collect_view();

    view! {
        <table class="diff-table diff-table--split" role="presentation">
            <thead class="diff-split__head">
                <tr>
                    <th colspan="2" scope="col">{left_col_label}</th>
                    <th colspan="2" scope="col">"After"</th>
                </tr>
            </thead>
            {sections}
        </table>
    }
    .into_any()
}

/// Rich inline workspace diff card rendered in `section.stream`.
///
/// Collapsed by default (`<details>` without `open`), with full-width header, structured hunk
/// unified diff body, 1-click atomic revert, Open in Workspace, and Open full diff modal triggers.
pub fn workspace_edit_card(
    bootstrap: &ShellBootstrap,
    edit: &WorkspaceEditPillView,
    is_template: bool,
) -> impl IntoView + use<> {
    let style = bootstrap
        .agent(&edit.agent_id)
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();
    let revert_path = workspace_revert_api_path(&edit.agent_id, &edit.id);
    let can_revert = edit.reversible && !edit.reverted;
    let added = format!("+{}", edit.added_lines);
    let removed = format!("-{}", edit.removed_lines);
    let (badge_label, badge_class) = operation_badge(&edit.operation, edit.reverted);
    let (dir_prefix, file_name) = split_display_path(&edit.path);
    let dir_prefix = dir_prefix.to_string();
    let file_name = file_name.to_string();
    let workspace_dir = parent_workspace_dir(&edit.path).to_string();
    let existed_before = edit.operation != "created";

    let diff = edit
        .structured_diff
        .clone()
        .unwrap_or_else(|| parse_unified_fallback(&edit.diff_preview, existed_before));
    let truncated_lines = diff.truncated_lines;
    let diff_table = render_unified_table(&diff, false);

    let truncation_footer = (truncated_lines > 0).then(|| {
        let noun = if truncated_lines == 1 {
            "line"
        } else {
            "lines"
        };
        let label = format!("+{truncated_lines} more {noun}");
        view! {
            <div class="workspace-edit-pill__truncation">
                <span class="workspace-edit-pill__truncation-count">{label}</span>
                <button
                    type="button"
                    class="workspace-edit-pill__truncation-btn"
                    data-diff-open-modal
                    data-diff-modal-agent=edit.agent_id.clone()
                    data-diff-modal-entry=edit.id.clone()
                >
                    "Open full diff"
                </button>
            </div>
        }
    });

    view! {
        <div
            class="workspace-edit-pill"
            data-workspace-edit-pill
            data-workspace-edit-id=edit.id.clone()
            data-workspace-edit-agent=edit.agent_id.clone()
            data-workspace-edit-path=edit.path.clone()
            data-workspace-edit-reverted=if edit.reverted { "true" } else { "false" }
            data-can-revert=if can_revert { "true" } else { "false" }
            style=style
            hidden=is_template
        >
            <details
                class="workspace-edit-pill__details"
                data-workspace-edit-details
                data-workspace-edit-details-id=edit.id.clone()
            >
                <summary class="workspace-edit-pill__summary">
                    <span class="workspace-edit-pill__chevron-slot" inner_html=CHEVRON_SVG></span>
                    <span class="workspace-edit-pill__agent">
                        <span class="workspace-edit-pill__dot" aria-hidden="true"></span>
                        {bootstrap.display_name(&edit.agent_id)}
                    </span>
                    <span class=badge_class>{badge_label}</span>
                    <code class="workspace-edit-pill__path" title=edit.path.clone()>
                        {(!dir_prefix.is_empty()).then(|| view! {
                            <span class="workspace-edit-pill__dir">{dir_prefix}</span>
                        })}
                        <span class="workspace-edit-pill__file">{file_name}</span>
                    </code>
                    <span class="workspace-edit-pill__stats">
                        <span class="workspace-edit-pill__add">{added}</span>
                        <span class="workspace-edit-pill__del">{removed}</span>
                        {render_stat_pips(edit.added_lines, edit.removed_lines)}
                    </span>
                </summary>
                <div class="workspace-edit-pill__body">
                    <div class="workspace-edit-pill__scroll">
                        {diff_table}
                    </div>
                    {truncation_footer}
                </div>
            </details>
            <div class="workspace-edit-pill__actions">
                <button
                    type="button"
                    class="diff-icon-btn"
                    title="Open in Workspace"
                    aria-label="Open in Workspace"
                    data-diff-open-workspace
                    data-diff-workspace-agent=edit.agent_id.clone()
                    data-diff-workspace-dir=workspace_dir
                    data-diff-workspace-file=edit.path.clone()
                >
                    <span inner_html=WORKSPACE_ICON_SVG></span>
                </button>
                <button
                    type="button"
                    class="diff-icon-btn"
                    title="Open full diff"
                    aria-label="Open full diff"
                    data-diff-open-modal
                    data-diff-modal-agent=edit.agent_id.clone()
                    data-diff-modal-entry=edit.id.clone()
                >
                    <span inner_html=EXPAND_ICON_SVG></span>
                </button>
                <button
                    type="button"
                    class="routines__action workspace-edit-pill__revert"
                    data-workspace-revert=edit.id.clone()
                    data-workspace-revert-path=revert_path
                    data-workspace-expected-rev=edit.after_rev.clone()
                    hidden=!can_revert
                >
                    {inscription("Revert".to_string())}
                </button>
            </div>
            <p
                class="routines__notice workspace-edit-pill__error"
                role="alert"
                data-workspace-revert-conflict
                hidden
            >
                "Cannot revert: file was modified since this edit (or cannot be automatically restored)."
            </p>
            <p
                class="routines__notice workspace-edit-pill__error"
                role="alert"
                data-workspace-revert-error
                hidden
            >
                "Revert failed. Please try again."
            </p>
        </div>
    }
}

/// Inner console rendered inside `dialog[data-diff-dialog]` and returned by `GET /ui/diff`.
pub fn diff_console(bootstrap: &ShellBootstrap, model: &DiffModalModel) -> impl IntoView + use<> {
    let style = bootstrap
        .agent(&model.agent_id)
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();
    let agent_name = if model.agent_id.is_empty() {
        String::new()
    } else {
        bootstrap.display_name(&model.agent_id)
    };
    let (badge_label, badge_class) = operation_badge(&model.operation, model.reverted);
    let (dir_prefix, file_name) = split_display_path(&model.path);
    let dir_prefix = dir_prefix.to_string();
    let file_name = file_name.to_string();
    let workspace_dir = parent_workspace_dir(&model.path).to_string();
    let can_revert = !model.entry_id.is_empty() && model.reversible && !model.reverted;
    let revert_path = if model.agent_id.is_empty() || model.entry_id.is_empty() {
        String::new()
    } else {
        workspace_revert_api_path(&model.agent_id, &model.entry_id)
    };
    let added = format!("+{}", model.added_lines);
    let removed = format!("-{}", model.removed_lines);
    let has_entry = !model.entry_id.is_empty();

    let body = if let Some(ref err) = model.error {
        view! {
            <div class="diff-modal__empty">
                <p class="routines__notice" role="alert">{err.clone()}</p>
            </div>
        }
        .into_any()
    } else if let Some(ref diff) = model.diff {
        let unified = render_unified_table(diff, true);
        let split = render_split_table(diff);
        view! {
            <div class="diff-modal__panes">
                <div class="diff-modal__view diff-modal__view--unified">
                    {unified}
                </div>
                <div class="diff-modal__view diff-modal__view--split">
                    {split}
                </div>
            </div>
        }
        .into_any()
    } else {
        view! {
            <div class="diff-modal__empty">
                <p class="diff-empty-notice">"Loading diff…"</p>
            </div>
        }
        .into_any()
    };

    view! {
        <div
            class="diff-modal__console"
            data-diff-console
            data-diff-view="split"
            data-diff-context="hunks"
            data-diff-wrap="true"
            data-diff-entry-id=model.entry_id.clone()
            data-diff-agent-id=model.agent_id.clone()
            data-diff-reverted=if model.reverted { "true" } else { "false" }
            style=style
        >
            <header class="diff-modal__header">
                <div class="diff-modal__identity">
                    {has_entry.then(|| view! {
                        <span class="workspace-edit-pill__agent">
                            <span class="workspace-edit-pill__dot" aria-hidden="true"></span>
                            {agent_name}
                        </span>
                        <span class=badge_class>{badge_label}</span>
                        <code class="diff-modal__path" title=model.path.clone()>
                            {(!dir_prefix.is_empty()).then(|| view! {
                                <span class="workspace-edit-pill__dir">{dir_prefix}</span>
                            })}
                            <span class="workspace-edit-pill__file">{file_name}</span>
                        </code>
                        <span class="workspace-edit-pill__stats">
                            <span class="workspace-edit-pill__add">{added}</span>
                            <span class="workspace-edit-pill__del">{removed}</span>
                            {render_stat_pips(model.added_lines, model.removed_lines)}
                        </span>
                    })}
                </div>
                <div class="diff-modal__controls">
                    <div class="diff-segmented" role="group" aria-label="Diff layout">
                        <button
                            type="button"
                            class="diff-segmented__btn"
                            data-diff-view-btn="split"
                            aria-pressed="true"
                        >
                            "Split"
                        </button>
                        <button
                            type="button"
                            class="diff-segmented__btn"
                            data-diff-view-btn="unified"
                            aria-pressed="false"
                        >
                            "Unified"
                        </button>
                    </div>
                    <button
                        type="button"
                        class="diff-ctrl-btn"
                        data-diff-context-toggle
                        aria-pressed="false"
                        title="Toggle full file context"
                    >
                        "Full file"
                    </button>
                    <button
                        type="button"
                        class="diff-ctrl-btn"
                        data-diff-wrap-toggle
                        aria-pressed="true"
                        title="Toggle line wrapping"
                    >
                        "Wrap"
                    </button>
                    <button
                        type="button"
                        class="diff-ctrl-btn"
                        data-diff-open-workspace
                        data-diff-workspace-agent=model.agent_id.clone()
                        data-diff-workspace-dir=workspace_dir
                        data-diff-workspace-file=model.path.clone()
                        hidden=!has_entry
                    >
                        <span inner_html=WORKSPACE_ICON_SVG></span>
                        <span>"Workspace"</span>
                    </button>
                    <button
                        type="button"
                        class="routines__action diff-modal__revert"
                        data-diff-modal-revert=model.entry_id.clone()
                        data-workspace-revert-path=revert_path
                        data-workspace-expected-rev=model.after_rev.clone()
                        hidden=!can_revert
                    >
                        {inscription("Revert".to_string())}
                    </button>
                    <button
                        type="button"
                        class="diff-icon-btn"
                        data-diff-fullscreen-toggle
                        aria-pressed="false"
                        title="Toggle fullscreen"
                        aria-label="Toggle fullscreen"
                    >
                        <span inner_html=FULLSCREEN_ICON_SVG></span>
                    </button>
                    <button
                        type="button"
                        class="diff-icon-btn"
                        data-diff-close
                        title="Close (Esc)"
                        aria-label="Close diff viewer"
                    >
                        <span inner_html=CLOSE_ICON_SVG></span>
                    </button>
                </div>
            </header>
            <p
                class="routines__notice diff-modal__alert"
                role="alert"
                data-diff-revert-conflict
                hidden
            >
                "Cannot revert: file was modified since this edit (or cannot be automatically restored)."
            </p>
            <p
                class="routines__notice diff-modal__alert"
                role="alert"
                data-diff-revert-error
                hidden
            >
                "Revert failed. Please try again."
            </p>
            <div class="diff-modal__body">
                {body}
            </div>
        </div>
    }
}

/// Modal dialog wrapper mounted in `main.cosmos`.
pub fn diff_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = DiffModalModel::default();
    view! {
        <dialog
            class="genesis__dialog routines__dialog diff__dialog"
            data-diff-dialog
            data-diff-fullscreen="false"
            data-diff-ui-path=UI_DIFF_PATH
            aria-label="Diff viewer"
        >
            {diff_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/diff`.
pub fn diff_console_html(bootstrap: &ShellBootstrap, model: &DiffModalModel) -> String {
    ssr_render_to_html(|| diff_console(bootstrap, model))
}
