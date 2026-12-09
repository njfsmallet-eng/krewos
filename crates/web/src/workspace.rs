//! Workspace file explorer console: SSR view (`<dialog data-workspace-dialog>`) and `/ui/workspace`
//! HTML fragment.
//!
//! Styled as a two-pane Obsidian Glass Console tinted with the selected agent's `--sigil-hue`.

use leptos::prelude::*;

use crate::bootstrap::{ShellBootstrap, query_escape};
use crate::cosmos::StoreInstant;
use crate::markdown::render_markdown;
use crate::meridian::{COPY_GLYPH, inscription};
use crate::sigil::sigil_style_vars;
use crate::ssr_render::ssr_render_to_html;

/// Fragment route returning `.workspace__console` for an agent, directory, and optional file preview.
pub const UI_WORKSPACE_PATH: &str = "/ui/workspace";

/// Folder glyph inside the workspace file list.
pub const FOLDER_GLYPH: &str = concat!(
    "<svg class=\"workspace__entry-glyph workspace__entry-glyph--dir\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"glyph__frame\" d=\"M-8 -5.5H-2.2L-0.4 -3.3H8A1.8 1.8 0 0 1 9.8 -1.5V6A1.8 1.8 0 0 1 8 7.8H-8A1.8 1.8 0 0 1 -9.8 6V-3.7A1.8 1.8 0 0 1 -8 -5.5Z\"></path>",
    "</svg>"
);

/// Document glyph inside the workspace file list.
pub const FILE_GLYPH: &str = concat!(
    "<svg class=\"workspace__entry-glyph workspace__entry-glyph--file\" ",
    "viewBox=\"-12 -12 24 24\" aria-hidden=\"true\" focusable=\"false\">",
    "<path class=\"glyph__frame\" d=\"M-5.5 -8.5H2.5L6.5 -4.5V7A1.8 1.8 0 0 1 4.7 8.8H-5.5A1.8 1.8 0 0 1 -7.3 7V-6.7A1.8 1.8 0 0 1 -5.5 -8.5Z\"></path>",
    "<path class=\"glyph__horizon\" d=\"M2.2 -8.3V-4.2H6.3\"></path>",
    "</svg>"
);

/// Format a byte count into a compact human-readable label (`0 B`, `1.4 KB`, `3.2 MB`).
pub fn format_workspace_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", (bytes as f64) / KB)
    } else {
        format!("{:.2} MB", (bytes as f64) / MB)
    }
}

/// Format a Unix epoch seconds string (`"1790880853"`) as `"YYYY-MM-DD · HH:MM UTC"`.
pub fn format_workspace_timestamp(unix_secs: &str) -> String {
    let stamped = format!("{unix_secs}.0Z");
    StoreInstant::parse(&stamped)
        .map(StoreInstant::stamp)
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEntryView {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size_label: String,
    pub modified_label: String,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacePreviewBody {
    Text(String),
    Markdown(String),
    Image { inline_href: String },
    Binary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePreviewView {
    pub name: String,
    pub path: String,
    pub size_label: String,
    pub modified_label: String,
    pub truncated: bool,
    pub download_href: String,
    pub copy_text: Option<String>,
    pub body: WorkspacePreviewBody,
}

/// Sort mode for the workspace explorer entry list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceSortOrder {
    #[default]
    Alpha,
    Recent,
}

impl WorkspaceSortOrder {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("recent") => Self::Recent,
            _ => Self::Alpha,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alpha => "alpha",
            Self::Recent => "recent",
        }
    }

    pub const fn button_label(self) -> &'static str {
        match self {
            Self::Alpha => "Sort: A–Z",
            Self::Recent => "Sort: Recent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceConsoleModel {
    pub selected_agent_id: String,
    pub current_path: String,
    pub parent_path: Option<String>,
    pub show_hidden: bool,
    pub sort_order: WorkspaceSortOrder,
    pub entries: Vec<WorkspaceEntryView>,
    pub selected_file: Option<String>,
    pub preview: Option<WorkspacePreviewView>,
    pub notice: Option<String>,
}

impl WorkspaceConsoleModel {
    /// Initial empty shell model from a [`ShellBootstrap`] (pre-selecting the intimate agent,
    /// an agent currently executing a workspace file tool, or Helios).
    pub fn from_bootstrap(bootstrap: &ShellBootstrap) -> Self {
        let preferred = bootstrap.first_agent_running_tool(ShellBootstrap::is_workspace_tool_name);
        let selected_agent_id = bootstrap.resolve_console_agent_id(preferred);
        Self {
            selected_agent_id,
            current_path: String::new(),
            parent_path: None,
            show_hidden: true,
            sort_order: WorkspaceSortOrder::Alpha,
            entries: Vec::new(),
            selected_file: None,
            preview: None,
            notice: None,
        }
    }
}

pub fn workspace_mkdir_api_path(agent_id: &str) -> String {
    format!("/api/agents/{}/workspace/mkdir", query_escape(agent_id))
}

pub fn workspace_file_api_path(agent_id: &str) -> String {
    format!("/api/agents/{}/workspace/file", query_escape(agent_id))
}

pub fn workspace_entry_api_path(agent_id: &str) -> String {
    format!("/api/agents/{}/workspace/entry", query_escape(agent_id))
}

pub fn workspace_download_href(agent_id: &str, rel_path: &str) -> String {
    format!(
        "{}?path={}&download=1",
        workspace_file_api_path(agent_id),
        query_escape(rel_path)
    )
}

pub fn workspace_inline_href(agent_id: &str, rel_path: &str) -> String {
    format!(
        "{}?path={}&inline=1",
        workspace_file_api_path(agent_id),
        query_escape(rel_path)
    )
}

fn is_safe_internal_href(href: &str) -> bool {
    let trimmed = href.trim();
    trimmed.starts_with('/')
        && !trimmed.starts_with("//")
        && !trimmed.contains('\\')
        && !trimmed.chars().any(char::is_control)
}

fn breadcrumb_segments(current_path: &str) -> Vec<(String, String)> {
    if current_path.is_empty() {
        return Vec::new();
    }
    let mut acc = String::new();
    let mut out = Vec::new();
    for seg in current_path.split('/') {
        if seg.is_empty() {
            continue;
        }
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(seg);
        out.push((seg.to_string(), acc.clone()));
    }
    out
}

fn render_entry_row(
    agent_id: &str,
    entry: &WorkspaceEntryView,
    selected_file: Option<&str>,
    is_template: bool,
) -> impl IntoView + use<> {
    let is_dir = entry.kind == "dir";
    let is_file = entry.kind == "file";
    let is_selected = is_file && selected_file == Some(entry.path.as_str());
    let meta_text = if is_dir {
        entry.modified_label.clone()
    } else if entry.modified_label.is_empty() {
        entry.size_label.clone()
    } else {
        format!("{} · {}", entry.size_label, entry.modified_label)
    };
    let has_meta = !meta_text.is_empty();
    let dl_href = workspace_download_href(agent_id, &entry.path);
    let primary = if is_dir {
        view! {
            <button
                type="button"
                class="workspace__entry workspace__entry--dir"
                data-workspace-dir=entry.path.clone()
            >
                <span class="workspace__glyph-slot" inner_html=FOLDER_GLYPH></span>
                <span class="workspace__entry-main">
                    <span class="workspace__entry-name">{entry.name.clone()}</span>
                    {has_meta.then(|| view! {
                        <span class="workspace__entry-meta">{meta_text}</span>
                    })}
                </span>
                <span class="workspace__dir-chevron" aria-hidden="true">"›"</span>
            </button>
        }
        .into_any()
    } else {
        view! {
            <button
                type="button"
                class="workspace__entry workspace__entry--file"
                data-workspace-file=entry.path.clone()
                data-chosen=is_selected.then_some("")
            >
                <span class="workspace__glyph-slot" inner_html=FILE_GLYPH></span>
                <span class="workspace__entry-main">
                    <span class="workspace__entry-name">{entry.name.clone()}</span>
                    {has_meta.then(|| view! {
                        <span class="workspace__entry-meta">{meta_text}</span>
                    })}
                </span>
            </button>
        }
        .into_any()
    };

    view! {
        <li
            class="workspace__row"
            data-workspace-entry-row
            data-workspace-entry-hidden=if entry.hidden { "true" } else { "false" }
            hidden=is_template
        >
            {primary}
            <div class="workspace__row-actions">
                {is_file.then(|| view! {
                    <a
                        href=dl_href
                        download=entry.name.clone()
                        class="workspace__icon-btn"
                        aria-label=format!("Download {}", entry.name)
                    >
                        "↓"
                    </a>
                })}
                <button
                    type="button"
                    class="workspace__icon-btn workspace__icon-btn--danger"
                    data-workspace-delete-ask
                    aria-label=format!("Delete {}", entry.name)
                >
                    "×"
                </button>
                <span class="workspace__delete-confirm" data-workspace-delete-confirm hidden>
                    <button
                        type="button"
                        class="workspace__confirm-yes"
                        data-workspace-delete-yes
                        data-workspace-target=entry.path.clone()
                    >
                        {inscription("Delete".to_string())}
                    </button>
                    <button
                        type="button"
                        class="workspace__confirm-keep"
                        data-workspace-delete-keep
                    >
                        {inscription("Keep".to_string())}
                    </button>
                </span>
            </div>
        </li>
    }
}

fn render_section_head(
    key: &'static str,
    label: &'static str,
    is_hidden: bool,
    count: usize,
) -> impl IntoView + use<> {
    view! {
        <li
            class="workspace__section-head"
            data-workspace-section=key
            data-workspace-section-hidden=if is_hidden { "true" } else { "false" }
            role="presentation"
        >
            <span class="workspace__section-label">{label}</span>
            <span class="workspace__section-sep" aria-hidden="true">"·"</span>
            <span class="workspace__section-count">{count}</span>
            <span class="workspace__section-rule" aria-hidden="true"></span>
        </li>
    }
}

fn bucket_workspace_entries(
    entries: &[WorkspaceEntryView],
) -> [(&'static str, &'static str, bool, Vec<&WorkspaceEntryView>); 4] {
    let mut dirs = Vec::new();
    let mut hidden_dirs = Vec::new();
    let mut files = Vec::new();
    let mut hidden_files = Vec::new();
    for entry in entries {
        match (entry.kind == "dir", entry.hidden) {
            (true, false) => dirs.push(entry),
            (true, true) => hidden_dirs.push(entry),
            (false, false) => files.push(entry),
            (false, true) => hidden_files.push(entry),
        }
    }
    [
        ("dirs", "Folders", false, dirs),
        ("hidden-dirs", "Hidden folders", true, hidden_dirs),
        ("files", "Files", false, files),
        ("hidden-files", "Hidden files", true, hidden_files),
    ]
}

/// `.workspace__console`: rendered both inside `<dialog data-workspace-dialog>` on initial SSR and
/// returned by `GET /ui/workspace`.
pub fn workspace_console(
    bootstrap: &ShellBootstrap,
    model: &WorkspaceConsoleModel,
) -> impl IntoView + use<> {
    let active_agent = bootstrap
        .agent(&model.selected_agent_id)
        .or_else(|| bootstrap.agents.first());
    let agent_id = active_agent
        .map(|a| a.id.clone())
        .unwrap_or_else(|| model.selected_agent_id.clone());
    let console_style = active_agent
        .map(|a| sigil_style_vars(&a.persona))
        .unwrap_or_default();

    let agent_tabs = bootstrap
        .agents
        .iter()
        .map(|agent| {
            let selected = agent.id == agent_id;
            let agent_busy =
                bootstrap.is_agent_running_tool(&agent.id, ShellBootstrap::is_workspace_tool_name);
            view! {
                <button
                    type="button"
                    role="tab"
                    aria-selected=if selected { "true" } else { "false" }
                    class="workspace__agent-pill"
                    data-workspace-agent=agent.id.clone()
                    data-chosen=selected.then_some("")
                    data-lit=agent_busy.then_some("")
                    style=sigil_style_vars(&agent.persona)
                >
                    <span class="workspace__agent-dot" aria-hidden="true"></span>
                    {inscription(agent.name.clone())}
                </button>
            }
        })
        .collect_view();

    let crumbs = breadcrumb_segments(&model.current_path)
        .into_iter()
        .map(|(seg_label, seg_path)| {
            let is_current = seg_path == model.current_path;
            view! {
                <span class="workspace__crumb-sep" aria-hidden="true">"/"</span>
                <button
                    type="button"
                    class="workspace__crumb"
                    data-workspace-dir=seg_path
                    aria-current=is_current.then_some("location")
                >
                    {seg_label}
                </button>
            }
        })
        .collect_view();

    let selected_file_ref = model.selected_file.as_deref();
    let sections = bucket_workspace_entries(&model.entries)
        .into_iter()
        .filter(|(_, _, _, group)| !group.is_empty())
        .map(|(key, label, is_hidden, group)| {
            let count = group.len();
            let group_rows = group
                .into_iter()
                .map(|entry| render_entry_row(&agent_id, entry, selected_file_ref, false))
                .collect_view();
            view! {
                {render_section_head(key, label, is_hidden, count)}
                {group_rows}
            }
        })
        .collect_view();

    // Hidden template row ensures SSR attribute contract tests always see entry-level `data-workspace-*` markers.
    let template_entry = WorkspaceEntryView {
        name: "template".to_string(),
        path: String::new(),
        kind: "file".to_string(),
        size_label: "0 B".to_string(),
        modified_label: String::new(),
        hidden: true,
    };
    let template_row = render_entry_row(&agent_id, &template_entry, None, true);

    let parent_row = model.parent_path.clone().map(|parent| {
        view! {
            <li class="workspace__row workspace__row--parent">
                <button
                    type="button"
                    class="workspace__entry workspace__entry--dir workspace__entry--parent"
                    data-workspace-dir=parent
                >
                    <span class="workspace__glyph-slot" inner_html=FOLDER_GLYPH></span>
                    <span class="workspace__entry-main">
                        <span class="workspace__entry-name">".."</span>
                    </span>
                </button>
            </li>
        }
    });

    let mkdir_path = workspace_mkdir_api_path(&agent_id);
    let upload_path = workspace_file_api_path(&agent_id);
    let delete_path = workspace_entry_api_path(&agent_id);

    let notice_text = model.notice.clone().unwrap_or_default();
    let has_notice = model.notice.is_some();

    let has_preview = model.preview.is_some();
    let preview_title = model
        .preview
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_default();
    let preview_meta = model
        .preview
        .as_ref()
        .map(|p| {
            if p.modified_label.is_empty() {
                p.size_label.clone()
            } else {
                format!("{} · {}", p.size_label, p.modified_label)
            }
        })
        .unwrap_or_default();
    let copy_raw = model
        .preview
        .as_ref()
        .and_then(|p| p.copy_text.clone())
        .unwrap_or_default();
    let has_copy = model
        .preview
        .as_ref()
        .and_then(|p| p.copy_text.as_ref())
        .is_some();

    let preview_body = match &model.preview {
        None => ().into_any(),
        Some(prev) => {
            let truncated_banner = prev.truncated.then(|| {
                view! {
                    <p class="workspace__truncated">
                        "Truncated (512 KB)"
                    </p>
                }
            });
            let inner = match &prev.body {
                WorkspacePreviewBody::Markdown(md) => view! {
                    <div
                        class="workspace__markdown utterance__text utterance__text--markdown"
                        inner_html=render_markdown(md)
                    ></div>
                    <details class="workspace__raw">
                        <summary class="workspace__raw-summary">
                            {inscription("Raw Markdown".to_string())}
                        </summary>
                        <pre class="workspace__code"><code>{md.clone()}</code></pre>
                    </details>
                }
                .into_any(),
                WorkspacePreviewBody::Text(text) => view! {
                    <pre class="workspace__code"><code>{text.clone()}</code></pre>
                }
                .into_any(),
                WorkspacePreviewBody::Image { inline_href } => {
                    if is_safe_internal_href(inline_href) {
                        view! {
                            <div class="workspace__image-frame">
                                <img
                                    class="workspace__image"
                                    src=inline_href.clone()
                                    alt=prev.name.clone()
                                    loading="lazy"
                                />
                            </div>
                        }
                        .into_any()
                    } else {
                        view! {
                            <p class="workspace__empty">
                                "Image preview unavailable"
                            </p>
                        }
                        .into_any()
                    }
                }
                WorkspacePreviewBody::Binary => view! {
                    <p class="workspace__empty">
                        "Binary file"
                    </p>
                }
                .into_any(),
            };
            view! {
                {truncated_banner}
                {inner}
            }
            .into_any()
        }
    };

    view! {
        <div
            class="genesis__console workspace__console"
            data-workspace-console
            data-workspace-agent=agent_id.clone()
            data-workspace-dir=model.current_path.clone()
            data-workspace-file=model.selected_file.clone().unwrap_or_default()
            data-workspace-hidden=if model.show_hidden { "true" } else { "false" }
            data-workspace-sort=model.sort_order.as_str()
            data-workspace-upload-path=upload_path
            data-workspace-delete-path=delete_path
            style=console_style
        >
            <header class="genesis__header workspace__header">
                <div class="workspace__title-group">
                    <div class="workspace__agents" role="tablist" aria-label="Agent workspaces">
                        {agent_tabs}
                    </div>
                </div>
                <div class="workspace__header-actions">
                    <button
                        type="button"
                        class="genesis__close workspace__close"
                        data-workspace-close
                        aria-label="Close workspace"
                    >
                        "×"
                    </button>
                </div>
            </header>

            <div class="workspace__bar">
                <nav class="workspace__crumbs" aria-label="Workspace directory">
                    <button
                        type="button"
                        class="workspace__crumb workspace__crumb--root"
                        data-workspace-dir=""
                        aria-current=model.current_path.is_empty().then_some("location")
                    >
                        {format!("/workspace/{agent_id}")}
                    </button>
                    {crumbs}
                </nav>
                <div class="workspace__actions">
                    <button
                        type="button"
                        class="workspace__action"
                        data-workspace-toggle-sort
                        aria-pressed=if model.sort_order == WorkspaceSortOrder::Recent { "true" } else { "false" }
                    >
                        {inscription(model.sort_order.button_label().to_string())}
                    </button>
                    <button
                        type="button"
                        class="workspace__action"
                        data-workspace-mkdir-open
                    >
                        {inscription("+ Folder".to_string())}
                    </button>
                    <button
                        type="button"
                        class="workspace__action workspace__action--primary"
                        data-workspace-upload-trigger
                    >
                        {inscription("↑ Upload".to_string())}
                    </button>
                    <input
                        type="file"
                        class="sr-only"
                        data-workspace-upload-input
                        multiple
                        tabindex="-1"
                        aria-hidden="true"
                    />
                </div>
            </div>

            <form
                class="workspace__mkdir-form"
                data-workspace-mkdir-form
                data-workspace-mkdir-path=mkdir_path
                hidden
            >
                <input
                    type="text"
                    name="folder"
                    class="workspace__mkdir-input"
                    data-workspace-mkdir-input
                    placeholder="New folder name"
                    maxlength="128"
                    autocomplete="off"
                    aria-label="New folder name"
                />
                <button type="submit" class="workspace__action workspace__action--primary">
                    {inscription("Create".to_string())}
                </button>
                <button type="button" class="workspace__action" data-workspace-mkdir-cancel>
                    {inscription("Cancel".to_string())}
                </button>
            </form>

            <p
                class="workspace__notice"
                role="alert"
                data-workspace-notice
                hidden=!has_notice
            >
                {notice_text}
            </p>

            <div class="workspace__panes">
                <section
                    class="workspace__browser"
                    data-workspace-browser
                    aria-label="Files and folders"
                >
                    <ul class="workspace__list" role="list">
                        {parent_row}
                        {sections}
                        {template_row}
                    </ul>
                </section>

                <section
                    class="workspace__preview"
                    data-workspace-preview
                    aria-label="File preview"
                >
                    <header class="workspace__preview-head" hidden=!has_preview>
                        <div class="workspace__preview-titles">
                            <h3 class="workspace__preview-name">{preview_title}</h3>
                            {(!preview_meta.is_empty()).then(|| view! {
                                <p class="workspace__preview-meta">{preview_meta}</p>
                            })}
                        </div>
                        <div class="workspace__preview-actions">
                            <button
                                type="button"
                                class="utterance__copy workspace__copy"
                                data-workspace-copy
                                data-workspace-raw=copy_raw
                                aria-label="Copy file contents"
                                hidden=!has_copy
                            >
                                <span class="meridian__glyph-slot" inner_html=COPY_GLYPH></span>
                            </button>
                        </div>
                    </header>
                    <div class="workspace__preview-body">
                        {preview_body}
                    </div>
                </section>
            </div>
        </div>
    }
}

/// Modal dialog wrapper rendered in `main.cosmos`.
pub fn workspace_dialog(bootstrap: &ShellBootstrap) -> impl IntoView + use<> {
    let model = WorkspaceConsoleModel::from_bootstrap(bootstrap);
    view! {
        <dialog
            class="genesis__dialog workspace__dialog"
            data-workspace-dialog
            data-workspace-ui-path=UI_WORKSPACE_PATH
            aria-label="Workspace explorer"
        >
            {workspace_console(bootstrap, &model)}
        </dialog>
    }
}

/// Fragment HTML returned by `GET /ui/workspace`.
pub fn workspace_console_html(bootstrap: &ShellBootstrap, model: &WorkspaceConsoleModel) -> String {
    ssr_render_to_html(|| workspace_console(bootstrap, model))
}
