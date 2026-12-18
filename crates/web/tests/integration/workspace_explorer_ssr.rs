use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::Persona;
use krewos_web::shell_progressive::SHELL_JS_MODULES;
use krewos_web::styles::APP_CSS;
use krewos_web::workspace::{
    UI_WORKSPACE_PATH, WorkspaceConsoleModel, WorkspaceEntryView, WorkspacePreviewBody,
    WorkspacePreviewView, WorkspaceSortOrder, workspace_console_html, workspace_download_href,
    workspace_inline_href,
};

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
        ..Default::default()
    }
}

#[test]
fn cosmos_renders_workspace_meridian_station_and_modal_dialog() {
    let bootstrap = sample_bootstrap(CosmosView::Intimate("nyx".to_string()));
    let html = cosmos_html(&bootstrap);

    assert!(
        html.contains("data-circles-workspace"),
        "Meridian must include the Workspace station button"
    );
    assert!(
        html.contains("data-workspace-dialog") && !html.contains("data-workspace-fullscreen"),
        "main.cosmos must include the Frameless Split Workspace dialog without obsolete fullscreen attribute"
    );
    assert!(
        !APP_CSS.contains("data-workspace-fullscreen")
            && APP_CSS.contains(".workspace__dialog:modal"),
        "workspace dialog must use Frameless Split sizing without fullscreen override"
    );
    assert!(
        html.contains(&format!("data-workspace-ui-path=\"{UI_WORKSPACE_PATH}\"")),
        "dialog must point to the /ui/workspace fragment route"
    );
    assert!(
        html.contains("data-workspace-console") && html.contains("data-workspace-agent=\"nyx\""),
        "intimate view must pre-select the active agent in the Workspace console"
    );
    assert!(
        !html.contains("Empty directory")
            && !html.contains("No file selected")
            && !html.contains("Select a file on the left"),
        "empty workspace state must remain minimalist without placeholder instructions"
    );
    assert!(
        APP_CSS.contains(".workspace__preview-head[hidden] {\n  display: none;"),
        "preview header must be hidden when no file is selected"
    );
    let ws_header_rule = APP_CSS
        .split(".workspace__header {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".workspace__header rule");
    assert!(
        ws_header_rule.contains("flex-wrap: nowrap;")
            && ws_header_rule.contains("height: 2.75rem;")
            && ws_header_rule.contains("padding: 0 0.75rem 0 0.85rem;")
            && ws_header_rule.contains("border-bottom: 1px solid var(--border-subtle);"),
        "Explorer header must match Terminal's 2.75rem single-bar geometry so agent pills never shift horizontally: {ws_header_rule}"
    );
    assert!(
        APP_CSS.contains(
            ".workspace__close {\n  display: none;\n  flex: 0 0 auto;\n  align-self: center;"
        ) && APP_CSS
            .contains("@media (max-width: 720px) {\n  .workspace__close {\n    display: grid;"),
        "Explorer close button (×) must stay hidden on desktop and appear on narrow viewports"
    );
    let glyph_slot_rule = APP_CSS
        .split(".workspace__glyph-slot {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".workspace__glyph-slot rule");
    assert!(
        !glyph_slot_rule.contains("--sigil-hue")
            && APP_CSS.contains(".workspace__entry[data-chosen] .workspace__glyph-slot"),
        "Explorer folder/file icons must sit in neutral gray at rest and reserve --sigil-hue for the active entry: {glyph_slot_rule}"
    );
    assert!(
        APP_CSS.contains(".workspace__icon-btn--danger {\n  opacity: 0;\n  pointer-events: none;")
            && APP_CSS.contains(".workspace__row:hover .workspace__icon-btn--danger")
            && APP_CSS.contains(".workspace__row:focus-within .workspace__icon-btn--danger")
            && APP_CSS.contains(".workspace__markdown pre,\n.workspace__markdown .markdown-table {\n  background: var(--bg-recessed);"),
        "Explorer delete (×) buttons must stay hidden at rest and reveal on hover/focus, and Markdown code/table wells in the elevated right pane must use --bg-recessed"
    );
    assert!(
        APP_CSS.contains(
            ".workspace__entry--dir:not(.workspace__entry--parent) .workspace__glyph-slot"
        ) && APP_CSS.contains("--sigil-hue")
            && APP_CSS.contains("[data-workspace-entry-hidden=\"true\"]")
            && APP_CSS.contains("stroke-dasharray:")
            && APP_CSS.contains(".workspace__section-head {\n  position: sticky;\n  top: 0;")
            && APP_CSS.contains("background: var(--bg-canvas);")
            && APP_CSS.contains(".workspace__dir-chevron"),
        "Explorer CSS must tint non-parent folders with --sigil-hue, render dashed ghost icons for hidden entries, style sticky section headers on --bg-canvas, and reveal folder chevrons"
    );
}

#[test]
fn workspace_console_filters_hidden_entries_and_renders_markdown_preview() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let entries = vec![
        WorkspaceEntryView {
            name: ".agents".to_string(),
            path: ".agents".to_string(),
            kind: "dir".to_string(),
            size_label: "0 B".to_string(),
            modified_label: "2026-10-29 · 15:00 UTC".to_string(),
            hidden: true,
        },
        WorkspaceEntryView {
            name: "notes".to_string(),
            path: "notes".to_string(),
            kind: "dir".to_string(),
            size_label: "0 B".to_string(),
            modified_label: "2026-10-29 · 15:00 UTC".to_string(),
            hidden: false,
        },
        WorkspaceEntryView {
            name: "README.md".to_string(),
            path: "notes/README.md".to_string(),
            kind: "file".to_string(),
            size_label: "1.2 KB".to_string(),
            modified_label: "2026-10-29 · 15:05 UTC".to_string(),
            hidden: false,
        },
    ];

    let mut model = WorkspaceConsoleModel {
        selected_agent_id: "helios".to_string(),
        current_path: "notes".to_string(),
        parent_path: Some(String::new()),
        show_hidden: false,
        sort_order: WorkspaceSortOrder::Alpha,
        entries,
        selected_file: Some("notes/README.md".to_string()),
        preview: Some(WorkspacePreviewView {
            name: "README.md".to_string(),
            path: "notes/README.md".to_string(),
            size_label: "1.2 KB".to_string(),
            modified_label: "2026-10-29 · 15:05 UTC".to_string(),
            truncated: false,
            download_href: "/api/agents/helios/workspace/file?path=notes%2FREADME.md&download=1"
                .to_string(),
            copy_text: Some("# Mission Plan\n\nAll systems nominal.".to_string()),
            body: WorkspacePreviewBody::Markdown(
                "# Mission Plan\n\nAll systems nominal.".to_string(),
            ),
        }),
        notice: None,
    };

    let html_default = workspace_console_html(&bootstrap, &model);
    assert!(
        !html_default.contains("<span class=\"genesis__eyebrow\">Explorer</span>")
            && !html_default.contains("Workspace ·"),
        "Explorer console header must omit the redundant uppercase 'Explorer' eyebrow so agent pills align with Terminal"
    );
    assert!(
        html_default.contains("data-workspace-dir=\".agents\"")
            && html_default.contains("data-workspace-dir=\"notes\"")
            && !html_default.contains("Parent directory")
            && !html_default.contains("Folder ·"),
        "both dotfiles (.agents) and regular directories (notes) must always be rendered without redundant 'Parent directory' or 'Folder ·' labels"
    );
    assert!(
        !html_default.contains("data-workspace-fullscreen-toggle")
            && !html_default.contains("console-fs-btn")
            && !html_default.contains("⤢ Expand")
            && !html_default.contains("⤡ Restore")
            && !html_default.contains("data-workspace-open-terminal")
            && !html_default.contains("data-workspace-toggle-hidden")
            && !html_default.contains("↓ Download")
            && html_default.contains("aria-label=\"Download README.md\""),
        "Explorer must omit Expand/Restore, >_ Terminal, Hidden (.), and right-pane ↓ Download while keeping per-file ↓ download buttons"
    );
    assert!(
        html_default.contains("data-workspace-sort=\"alpha\"")
            && html_default.contains("data-workspace-toggle-sort")
            && html_default.contains("data-inscription=\"Sort: A–Z\""),
        "default workspace sort must be alpha (Sort: A–Z)"
    );
    assert!(
        html_default.contains("<h1>Mission Plan</h1>"),
        "Markdown preview must render HTML headings"
    );
    assert!(
        html_default.contains("Raw Markdown"),
        "Markdown preview must include collapsible raw source"
    );
    assert!(
        html_default.contains("data-workspace-delete-ask")
            && html_default.contains("data-workspace-delete-confirm")
            && html_default.contains("data-workspace-delete-yes")
            && html_default.contains("data-workspace-delete-keep"),
        "each entry row must render the 2-step inline delete confirmation"
    );

    model.sort_order = WorkspaceSortOrder::Recent;
    let html_recent = workspace_console_html(&bootstrap, &model);
    assert!(
        html_recent.contains("data-workspace-dir=\".agents\""),
        "dotfiles must remain rendered in recent sort mode"
    );
    assert!(
        html_recent.contains("data-workspace-sort=\"recent\"")
            && html_recent.contains("data-inscription=\"Sort: Recent\""),
        "console state must record recent sort mode and update button inscription"
    );

    if let Some(prev) = model.preview.as_mut() {
        prev.truncated = true;
        prev.body = WorkspacePreviewBody::Binary;
    }
    let html_binary = workspace_console_html(&bootstrap, &model);
    assert!(
        html_binary.contains("Truncated (512 KB)")
            && html_binary.contains(">Binary file<")
            && !html_binary.contains("Preview capped")
            && !html_binary.contains("use Download to save"),
        "truncated and binary preview messages must stay concise"
    );
}

#[test]
fn workspace_transitions_keep_panel_opaque_and_patch_in_place() {
    let pending_rule = APP_CSS
        .split(".workspace__console[data-pending] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("workspace pending rule");
    assert!(
        !pending_rule.contains("opacity:"),
        "workspace pending state must never lower panel opacity and expose what is behind it: {pending_rule}"
    );

    assert!(
        !APP_CSS.contains("mc-conv-lane-in 520ms var(--ease-out) 110ms both")
            && !APP_CSS.contains("mc-conv-lane-in 560ms var(--ease-out) 160ms both")
            && APP_CSS.contains("mc-conv-lane-in 520ms var(--ease-out) 110ms backwards")
            && APP_CSS.contains("mc-conv-lane-in 560ms var(--ease-out) 160ms backwards"),
        "conversation lane entrance animation must use backwards fill so modal dialogs can fade .stream and .souffle to opacity 0"
    );

    let ws_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "92_workspace.js")
        .map(|(_, src)| *src)
        .expect("92_workspace.js module");
    assert!(
        !ws_js.contains("consoleEl.replaceWith(next)")
            && ws_js.contains("copyAttributes(next, consoleEl)")
            && ws_js.contains("consoleEl.replaceChildren(")
            && ws_js.contains("workspaceTicket")
            && !ws_js.contains("data-workspace-fullscreen-toggle")
            && ws_js.contains("syncOrbitPause")
            && ws_js.contains("data-workspace-toggle-sort")
            && ws_js.contains("data-workspace-sort")
            && ws_js.contains("switchCosmosToAgent(preferredAgent)")
            && ws_js.contains("switchCosmosToAgent(nextAgent)"),
        "refreshWorkspace must patch consoleEl attributes and children in place, guard against stale out-of-order responses, omit obsolete fullscreen toggle, sync orbit pause, wire sort toggling, and switch the background Cosmos view on modal open and agent click"
    );
}

#[test]
fn workspace_image_preview_rejects_external_or_unsafe_hrefs() {
    let bootstrap = sample_bootstrap(CosmosView::Intimate("nyx".to_string()));
    for unsafe_href in [
        "https://evil.example/pixel.png",
        "//evil.example/pixel.png",
        "javascript:alert(1)",
        "data:image/svg+xml,<svg onload=alert(1)>",
        "/api/agents/nyx/workspace/file?path=ok\u{0000}.png",
        "\\\\evil.example\\share\\img.png",
    ] {
        let mut model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
        model.preview = Some(WorkspacePreviewView {
            name: "diagram.png".into(),
            path: "diagram.png".into(),
            size_label: "4.0 KB".into(),
            modified_label: "2026-11-10 · 12:00 UTC".into(),
            truncated: false,
            download_href: unsafe_href.into(),
            copy_text: None,
            body: WorkspacePreviewBody::Image {
                inline_href: unsafe_href.into(),
            },
        });
        let html = workspace_console_html(&bootstrap, &model);
        assert!(
            !html.contains("<img")
                && !html.contains("evil.example")
                && !html.contains("javascript:")
                && !html.contains("data:image"),
            "unsafe workspace image preview href must never render <img src=...>: {unsafe_href}\n{html}"
        );
    }

    let mut safe_model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
    safe_model.preview = Some(WorkspacePreviewView {
        name: "diagram.png".into(),
        path: "docs/diagram.png".into(),
        size_label: "4.0 KB".into(),
        modified_label: "2026-11-10 · 12:00 UTC".into(),
        truncated: false,
        download_href: workspace_download_href("nyx", "docs/diagram.png"),
        copy_text: None,
        body: WorkspacePreviewBody::Image {
            inline_href: workspace_inline_href("nyx", "docs/diagram.png"),
        },
    });
    let safe_html = workspace_console_html(&bootstrap, &safe_model);
    assert!(
        safe_html.contains("class=\"workspace__image\"")
            && safe_html.contains(
                "src=\"/api/agents/nyx/workspace/file?path=docs%2Fdiagram.png&amp;inline=1\""
            ),
        "internal relative workspace image preview href must render cleanly: {safe_html}"
    );
}

#[test]
fn workspace_file_tools_light_meridian_explorer_pill_and_refresh_on_mutation() {
    use krewos_events::Presence;
    use krewos_web::bootstrap::{LiveTurnView, PresenceView};

    let mut bootstrap = sample_bootstrap(CosmosView::Field);
    assert!(
        ShellBootstrap::WORKSPACE_TOOL_NAMES.contains(&"lsp"),
        "`lsp` must be registered as a workspace Explorer tool in ShellBootstrap"
    );
    for tool_name in ShellBootstrap::WORKSPACE_TOOL_NAMES {
        assert_eq!(
            ShellBootstrap::tool_console_target(tool_name),
            Some("workspace"),
            "`{tool_name}` must route live tool pill clicks to the Workspace Explorer console"
        );
    }
    assert_eq!(
        ShellBootstrap::tool_console_target("shell_exec"),
        Some("terminal")
    );

    bootstrap.presence.insert(
        "nyx".into(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("edit_file".into()),
        },
    );
    bootstrap.live.push(LiveTurnView {
        agent_id: "nyx".into(),
        draft: None,
        tool_name: Some("edit_file".into()),
    });

    assert_eq!(
        bootstrap.workspace_tool_hue(),
        None,
        "Cosmos (field) view must keep Meridian Explorer station quiet even when Nyx edits a file"
    );

    let model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
    assert_eq!(
        model.selected_agent_id, "nyx",
        "Explorer opened from Field view must pre-select the agent actively running a workspace file tool"
    );
    let console_html = workspace_console_html(&bootstrap, &model);
    assert!(
        console_html.contains("data-workspace-agent=\"nyx\"") && console_html.contains("data-lit"),
        "Explorer agent pill must mark the active file-editing agent with `data-lit`: {console_html}"
    );

    let mut intimate_helios = sample_bootstrap(CosmosView::Intimate("helios".into()));
    intimate_helios.presence = bootstrap.presence.clone();
    assert_eq!(
        intimate_helios.workspace_tool_hue(),
        None,
        "Helios intimate view must not show Nyx's Explorer activity"
    );

    let nyx_hue = bootstrap.agent("nyx").expect("nyx").persona.hue().get();
    let mut intimate_nyx = sample_bootstrap(CosmosView::Intimate("nyx".into()));
    intimate_nyx.presence = bootstrap.presence.clone();
    intimate_nyx.live = bootstrap.live.clone();
    assert_eq!(
        intimate_nyx.workspace_tool_hue(),
        Some(nyx_hue),
        "Meridian Explorer station must take Nyx's sigil hue in Nyx's intimate view"
    );
    let cosmos = cosmos_html(&intimate_nyx);
    assert!(
        cosmos.contains("data-tool-console=\"workspace\""),
        "live stream line must annotate `edit_file` with `data-tool-console=\"workspace\"`"
    );

    let circles_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .map(|(_, src)| *src)
        .expect("90_circles.js");
    let ws_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "92_workspace.js")
        .map(|(_, src)| *src)
        .expect("92_workspace.js");

    assert!(
        circles_js.contains("isWorkspaceToolName")
            && circles_js.contains("isWorkspaceToolName(toolName) ? \"busy\" : \"\""),
        "90_circles.js must light `[data-circles-workspace]` when the active intimate agent runs a workspace file tool"
    );
    assert!(
        ws_js.contains("data-tool-console")
            && ws_js.contains("openWorkspaceModal({ agent })")
            && ws_js.contains("onEvent(\"tool.end\"")
            && ws_js.contains("event.result.mutated !== true"),
        "92_workspace.js must open Explorer on live workspace pill click and refresh on mutated tool.end"
    );
}

#[test]
fn meridian_consoles_prefer_lit_agent_outside_intimate_view_and_sync_pill_lit_on_presence() {
    let circles_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "90_circles.js")
        .map(|(_, src)| *src)
        .expect("90_circles.js");
    let ws_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "92_workspace.js")
        .map(|(_, src)| *src)
        .expect("92_workspace.js");
    let br_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "93_browser.js")
        .map(|(_, src)| *src)
        .expect("93_browser.js");
    let term_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "96_terminal.js")
        .map(|(_, src)| *src)
        .expect("96_terminal.js");

    // 1. All 3 per-agent consoles must resolve the `[data-lit]` active agent before falling back to `firstAgent`.
    for (label, src, pill_sel) in [
        ("92_workspace.js", ws_js, ".workspace__agent-pill[data-lit]"),
        ("93_browser.js", br_js, ".browser__agent-pill[data-lit]"),
        ("96_terminal.js", term_js, ".terminal__agent-pill[data-lit]"),
    ] {
        assert!(
            src.contains(pill_sel),
            "{label} must prioritize `{pill_sel}` when opening from Field/Circle view"
        );
    }

    // 2. Live `presence.changed` events must toggle `data-lit` on Workspace, Browser, and Terminal agent pills.
    assert!(
        circles_js.contains("data-workspace-agent")
            && circles_js.contains("data-browser-agent")
            && circles_js.contains("toggleAttribute(\"data-lit\""),
        "90_circles.js must sync `data-lit` on workspace and browser agent pills on presence.changed"
    );
    assert!(
        term_js.contains("onEvent(\"presence.changed\"")
            && term_js.contains("toggleAttribute(\"data-lit\""),
        "96_terminal.js must sync `data-lit` on terminal agent pills on presence.changed"
    );
}

#[test]
fn workspace_console_groups_four_entry_categories_with_sticky_headers_and_counts() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let make_entry = |name: &str, kind: &str, hidden: bool| WorkspaceEntryView {
        name: name.to_string(),
        path: name.to_string(),
        kind: kind.to_string(),
        size_label: if kind == "dir" {
            "0 B".to_string()
        } else {
            "1.0 KB".to_string()
        },
        modified_label: "2026-12-09 · 10:00 UTC".to_string(),
        hidden,
    };

    // Mixed input order: hidden file, hidden dir, normal file, two normal dirs
    let model = WorkspaceConsoleModel {
        selected_agent_id: "helios".to_string(),
        current_path: "sub".to_string(),
        parent_path: Some(String::new()),
        show_hidden: true,
        sort_order: WorkspaceSortOrder::Alpha,
        entries: vec![
            make_entry(".env", "file", true),
            make_entry(".git", "dir", true),
            make_entry("README.md", "file", false),
            make_entry("docs", "dir", false),
            make_entry("src", "dir", false),
        ],
        selected_file: None,
        preview: None,
        notice: None,
    };

    let html = workspace_console_html(&bootstrap, &model);
    let pos_parent = html.find("workspace__row--parent").expect("parent row");
    let pos_sec_dirs = html
        .find("data-workspace-section=\"dirs\"")
        .expect("dirs section");
    let pos_docs = html.find("data-workspace-dir=\"docs\"").expect("docs dir");
    let pos_src = html.find("data-workspace-dir=\"src\"").expect("src dir");
    let pos_sec_hdirs = html
        .find("data-workspace-section=\"hidden-dirs\"")
        .expect("hidden-dirs section");
    let pos_git = html
        .find("data-workspace-dir=\".git\"")
        .expect(".git hidden dir");
    let pos_sec_files = html
        .find("data-workspace-section=\"files\"")
        .expect("files section");
    let pos_readme = html
        .find("data-workspace-file=\"README.md\"")
        .expect("README.md");
    let pos_sec_hfiles = html
        .find("data-workspace-section=\"hidden-files\"")
        .expect("hidden-files section");
    let pos_env = html
        .find("data-workspace-file=\".env\"")
        .expect(".env hidden file");

    assert!(
        pos_parent < pos_sec_dirs
            && pos_sec_dirs < pos_docs
            && pos_docs < pos_src
            && pos_src < pos_sec_hdirs
            && pos_sec_hdirs < pos_git
            && pos_git < pos_sec_files
            && pos_sec_files < pos_readme
            && pos_readme < pos_sec_hfiles
            && pos_sec_hfiles < pos_env,
        "Explorer must emit parent row then the 4 grouped sections in order: {html}"
    );
    assert!(
        html.contains("data-workspace-section=\"dirs\" data-workspace-section-hidden=\"false\"")
            && html.contains(">Folders<")
            && html.contains(">2<")
            && html.contains(
                "data-workspace-section=\"hidden-dirs\" data-workspace-section-hidden=\"true\""
            )
            && html.contains(">Hidden folders<")
            && html.contains(
                "data-workspace-section=\"files\" data-workspace-section-hidden=\"false\""
            )
            && html.contains(">Files<")
            && html.contains(
                "data-workspace-section=\"hidden-files\" data-workspace-section-hidden=\"true\""
            )
            && html.contains(">Hidden files<"),
        "section headers must carry English labels, hidden flags, and exact counts: {html}"
    );

    // Folders (2 normal + 1 hidden) get `.workspace__dir-chevron`, while `..` and files do not.
    assert_eq!(
        html.matches("workspace__dir-chevron").count(),
        3,
        "only non-parent folder rows should render `.workspace__dir-chevron`: {html}"
    );

    // Empty directory must emit zero section headers (hidden template_row must never count).
    let empty_model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
    let empty_html = workspace_console_html(&bootstrap, &empty_model);
    assert!(
        !empty_html.contains("data-workspace-section="),
        "empty workspace must emit zero section headers: {empty_html}"
    );

    // Partial directory (only normal files) must emit only the `files` section.
    let mut files_only_model = WorkspaceConsoleModel::from_bootstrap(&bootstrap);
    files_only_model.entries = vec![make_entry("only.txt", "file", false)];
    let files_only_html = workspace_console_html(&bootstrap, &files_only_model);
    assert!(
        files_only_html.contains("data-workspace-section=\"files\"")
            && !files_only_html.contains("data-workspace-section=\"dirs\"")
            && !files_only_html.contains("data-workspace-section=\"hidden-dirs\"")
            && !files_only_html.contains("data-workspace-section=\"hidden-files\""),
        "partial directory must emit only non-empty section headers: {files_only_html}"
    );
}
