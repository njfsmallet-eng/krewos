use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap, WorkspaceEditPillView};
use krewos_web::cosmos::{cosmos_html, stream_html};
use krewos_web::diff::{
    DiffLineKind, DiffModalModel, DiffSection, DiffStatus, INLINE_DIFF_MAX_LINES, PipKind,
    UI_DIFF_PATH, compute_full_diff, compute_inline_diff, diff_console_html,
    proportional_stat_pips, split_display_path,
};
use krewos_web::persona::Persona;
use krewos_web::styles::APP_CSS;

fn sample_bootstrap() -> ShellBootstrap {
    let mut b = ShellBootstrap {
        view: CosmosView::Intimate("casey".into()),
        active_thread_id: Some("dm_casey".into()),
        ..ShellBootstrap::default()
    };
    b.agents.push(AgentListItem {
        id: "casey".into(),
        name: "Casey".into(),
        title: "Infra Lead".into(),
        description: "Infrastructure specialist".into(),
        persona: Persona::derived_from_seed("casey"),
    });
    b
}

#[test]
fn multi_hunk_diff_collapses_unchanged_middle_into_a_gap_with_exact_line_numbers() {
    let mut before_lines: Vec<String> = (1..=30).map(|i| format!("line {i} steady")).collect();
    before_lines[1] = "line 2 old alpha".into();
    before_lines[27] = "line 28 old omega".into();
    let before = before_lines.join("\n");

    let mut after_lines: Vec<String> = (1..=30).map(|i| format!("line {i} steady")).collect();
    after_lines[1] = "line 2 new alpha".into();
    after_lines[27] = "line 28 new omega".into();
    let after = after_lines.join("\n");

    let diff = compute_full_diff(Some(&before), Some(&after), true);
    assert_eq!(diff.status, DiffStatus::Diff);
    assert_eq!(diff.truncated_lines, 0);

    let hunks: Vec<_> = diff
        .sections
        .iter()
        .filter_map(|s| match s {
            DiffSection::Hunk(h) => Some(h),
            DiffSection::Gap(_) => None,
        })
        .collect();
    assert_eq!(
        hunks.len(),
        2,
        "two distant edits must produce two separate hunks"
    );

    let gaps: Vec<_> = diff
        .sections
        .iter()
        .filter_map(|s| match s {
            DiffSection::Gap(g) => Some(g),
            DiffSection::Hunk(_) => None,
        })
        .collect();
    assert!(
        gaps.iter()
            .any(|g| g.hidden_count >= 18 && g.lines.len() == g.hidden_count),
        "unchanged middle lines must be collapsed into a gap with full expandable lines: {gaps:?}"
    );

    // First hunk must highlight only the changed word `old` -> `new` intraline.
    let del = hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == DiffLineKind::Removed)
        .expect("removed line");
    assert_eq!(del.old_line, Some(2));
    assert_eq!(del.new_line, None);
    assert!(
        del.spans
            .iter()
            .any(|s| s.emphasized && s.text.contains("old")),
        "deleted word must be intraline-emphasized: {:?}",
        del.spans
    );
    assert!(
        del.spans
            .iter()
            .any(|s| !s.emphasized && s.text.contains("alpha")),
        "unchanged suffix must not be emphasized: {:?}",
        del.spans
    );

    let add = hunks[0]
        .lines
        .iter()
        .find(|l| l.kind == DiffLineKind::Added)
        .expect("added line");
    assert_eq!(add.old_line, None);
    assert_eq!(add.new_line, Some(2));
    assert!(
        add.spans
            .iter()
            .any(|s| s.emphasized && s.text.contains("new")),
        "added word must be intraline-emphasized: {:?}",
        add.spans
    );

    // Split rows pair the deleted and added line on the same horizontal row.
    let paired = hunks[0]
        .split_rows
        .iter()
        .find(|r| {
            r.left
                .as_ref()
                .is_some_and(|l| l.kind == DiffLineKind::Removed)
        })
        .expect("paired split row");
    assert!(
        paired
            .right
            .as_ref()
            .is_some_and(|r| r.kind == DiffLineKind::Added),
        "modified line pair must align side-by-side in split view"
    );
}

#[test]
fn inline_diff_truncates_cleanly_at_ideal_18_line_budget_and_omits_gap_payload_lines() {
    assert_eq!(INLINE_DIFF_MAX_LINES, 18);
    let before = (1..=120)
        .map(|i| format!("old line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let after = (1..=120)
        .map(|i| format!("new line {i}"))
        .collect::<Vec<_>>()
        .join("\n");

    let inline = compute_inline_diff(Some(&before), Some(&after), true, INLINE_DIFF_MAX_LINES);
    assert_eq!(inline.status, DiffStatus::Diff);
    assert!(
        inline.truncated_lines > 0,
        "240 diff lines must report truncated_lines when capped at 18"
    );

    let full = compute_full_diff(Some(&before), Some(&after), true);
    assert_eq!(full.truncated_lines, 0, "full diff must not truncate");
}

#[test]
fn diff_statuses_cover_created_no_changes_and_unavailable() {
    let created = compute_full_diff(None, Some("alpha\nbeta\n"), false);
    assert_eq!(created.status, DiffStatus::Created);

    let same = compute_full_diff(Some("hello\n"), Some("hello\n"), true);
    assert_eq!(same.status, DiffStatus::NoChanges);

    let oversized = compute_full_diff(None, None, true);
    assert_eq!(oversized.status, DiffStatus::UnavailableOversizedOrBinary);
}

#[test]
fn split_path_and_proportional_pips_helpers_behave_accurately() {
    assert_eq!(split_display_path("AGENTS.md"), ("", "AGENTS.md"));
    assert_eq!(
        split_display_path("crates/web/src/diff.rs"),
        ("crates/web/src/", "diff.rs")
    );

    let only_add = proportional_stat_pips(10, 0);
    assert!(only_add.iter().all(|p| *p == PipKind::Added));

    let only_del = proportional_stat_pips(0, 10);
    assert!(only_del.iter().all(|p| *p == PipKind::Removed));

    let mixed = proportional_stat_pips(27, 57);
    assert!(mixed.contains(&PipKind::Added));
    assert!(mixed.contains(&PipKind::Removed));

    let zero = proportional_stat_pips(0, 0);
    assert!(zero.iter().all(|p| *p == PipKind::Neutral));
}

#[test]
fn inline_card_renders_collapsed_structured_diff_with_actions_outside_summary() {
    let mut b = sample_bootstrap();
    let before = (1..=110)
        .map(|i| format!("before {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let after = (1..=110)
        .map(|i| format!("after {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let inline = compute_inline_diff(Some(&before), Some(&after), true, 80);

    b.recent_workspace_edits = vec![WorkspaceEditPillView {
        id: "wedit_1".into(),
        agent_id: "casey".into(),
        path: "docs/AGENTS.md".into(),
        operation: "modified".into(),
        added_lines: 110,
        removed_lines: 110,
        after_rev: "rev_999".into(),
        reversible: true,
        reverted: false,
        diff_preview: String::new(),
        structured_diff: Some(inline),
        created_at: "1790880853.100000000Z".into(),
    }];

    let html = stream_html(&b);
    // Collapsed by default: `<details` must not carry bare `open`
    assert!(html.contains("data-workspace-edit-details"));
    assert!(!html.contains("data-workspace-edit-details-id=\"wedit_1\" open"));

    // Header anatomy: badge, split path, stats, 5-pip bar
    assert!(html.contains("Modified"));
    assert!(html.contains("docs/"));
    assert!(html.contains("AGENTS.md"));
    assert!(html.contains("docs/AGENTS.md"));
    assert!(html.contains("diff-pips"));
    assert!(html.contains("+110"));
    assert!(html.contains("-110"));

    // Structured diff body + explicit colgroup + truncation footer
    assert!(html.contains("<colgroup>"));
    assert!(html.contains("diff-col--ln"));
    assert!(html.contains("diff-col--code"));
    assert!(html.contains("diff-table--unified"));
    assert!(html.contains("diff-line--del"));
    assert!(html.contains("diff-line--add"));
    assert!(html.contains("data-diff-truncated=\"true\""));
    assert!(html.contains("more lines"));
    assert!(html.contains("Open full diff"));

    // All action buttons outside </summary>
    let summary_end = html.find("</summary>").expect("summary end");
    for attr in [
        "data-diff-open-workspace",
        "data-diff-open-modal",
        "data-workspace-revert=\"wedit_1\"",
    ] {
        let pos = html.find(attr).unwrap_or_else(|| panic!("missing {attr}"));
        assert!(pos > summary_end, "{attr} must appear outside <summary>");
    }
}

#[test]
fn reverted_card_dims_and_hides_revert_while_keeping_diff_inspectable() {
    let mut b = sample_bootstrap();
    b.recent_workspace_edits = vec![WorkspaceEditPillView {
        id: "wedit_rev".into(),
        agent_id: "casey".into(),
        path: "AGENTS.md".into(),
        operation: "created".into(),
        added_lines: 4,
        removed_lines: 0,
        after_rev: "rev_0".into(),
        reversible: true,
        reverted: true,
        diff_preview: String::new(),
        structured_diff: Some(compute_inline_diff(None, Some("a\nb\nc\nd\n"), false, 80)),
        created_at: "1790880853.100000000Z".into(),
    }];

    let html = stream_html(&b);
    assert!(html.contains("data-workspace-edit-reverted=\"true\""));
    assert!(html.contains("Reverted"));
    assert!(html.contains("diff-line--add"));
}

#[test]
fn cosmos_mounts_diff_dialog_and_diff_console_renders_unified_split_and_expandable_gaps() {
    let b = sample_bootstrap();
    let page = cosmos_html(&b);
    assert!(page.contains("data-diff-dialog"));
    assert!(page.contains(UI_DIFF_PATH));

    let mut before_lines: Vec<String> = (1..=25).map(|i| format!("ctx {i}")).collect();
    before_lines[1] = "ctx 2 old".into();
    before_lines[22] = "ctx 23 old".into();
    let mut after_lines: Vec<String> = (1..=25).map(|i| format!("ctx {i}")).collect();
    after_lines[1] = "ctx 2 new".into();
    after_lines[22] = "ctx 23 new".into();
    let full = compute_full_diff(
        Some(&before_lines.join("\n")),
        Some(&after_lines.join("\n")),
        true,
    );

    let model = DiffModalModel {
        entry_id: "wedit_42".into(),
        agent_id: "casey".into(),
        path: "infra/AGENTS.md".into(),
        operation: "modified".into(),
        added_lines: 2,
        removed_lines: 2,
        after_rev: "rev_42".into(),
        reversible: true,
        reverted: false,
        diff: Some(full),
        error: None,
    };
    let modal_html = diff_console_html(&b, &model);
    assert!(modal_html.contains("genesis__console diff-modal__console"));
    assert!(modal_html.contains("genesis__header diff-modal__header"));
    assert!(modal_html.contains("genesis__eyebrow"));
    assert!(modal_html.contains("data-diff-console"));
    assert!(modal_html.contains("data-diff-view-btn=\"split\""));
    assert!(modal_html.contains("data-diff-view-btn=\"unified\""));
    assert!(
        !modal_html.contains("data-diff-context-toggle"),
        "Full file is now the always-on default without a toggle button"
    );
    assert!(
        !modal_html.contains("data-diff-wrap-toggle"),
        "Wrap is now the always-on default without a toggle button"
    );
    assert!(modal_html.contains("data-diff-open-workspace"));
    assert!(modal_html.contains("data-diff-revert-ask"));
    assert!(modal_html.contains("data-diff-revert-confirm"));
    assert!(modal_html.contains("data-diff-revert-cancel"));
    assert!(modal_html.contains("data-diff-modal-revert"));
    assert!(modal_html.contains("Restore infra/AGENTS.md to before this edit?"));
    assert!(modal_html.contains("Confirm revert"));
    assert!(!modal_html.contains("data-diff-fullscreen-toggle"));
    assert!(!modal_html.contains("console-fs-btn"));
    assert!(!modal_html.contains("⤢ Expand"));
    assert!(!modal_html.contains("⤡ Restore"));
    assert!(modal_html.contains("genesis__close"));
    assert!(modal_html.contains("data-diff-close"));
    assert!(modal_html.contains("diff-table--unified"));
    assert!(modal_html.contains("diff-table--split"));
    assert!(modal_html.contains("diff-col--split-code"));
    assert!(
        modal_html.contains("ctx 12"),
        "full file lines must be rendered directly in modal"
    );
    assert!(modal_html.contains("diff-hl--del"));
    assert!(modal_html.contains("diff-hl--add"));
}

#[test]
fn inline_revert_requires_two_step_confirmation_bar_with_contextual_copy() {
    let mut b = sample_bootstrap();
    b.recent_workspace_edits = vec![
        WorkspaceEditPillView {
            id: "wedit_mod".into(),
            agent_id: "casey".into(),
            path: "swarm/AGENTS.md".into(),
            operation: "modified".into(),
            added_lines: 3,
            removed_lines: 1,
            after_rev: "rev_mod".into(),
            reversible: true,
            reverted: false,
            diff_preview: String::new(),
            structured_diff: Some(compute_inline_diff(Some("a\n"), Some("b\n"), true, 80)),
            created_at: "1790880853.100000000Z".into(),
        },
        WorkspaceEditPillView {
            id: "wedit_new".into(),
            agent_id: "casey".into(),
            path: "notes/new.md".into(),
            operation: "created".into(),
            added_lines: 2,
            removed_lines: 0,
            after_rev: "rev_new".into(),
            reversible: true,
            reverted: false,
            diff_preview: String::new(),
            structured_diff: Some(compute_inline_diff(None, Some("x\ny\n"), false, 80)),
            created_at: "1790880854.100000000Z".into(),
        },
    ];

    let html = stream_html(&b);
    assert!(html.contains("data-workspace-revert-ask"));
    assert!(html.contains("data-workspace-revert-confirm"));
    assert!(html.contains("data-workspace-revert-cancel"));
    assert!(html.contains("Restore swarm/AGENTS.md to before this edit?"));
    assert!(html.contains("Confirm revert"));
    assert!(html.contains("Delete newly created file notes/new.md?"));
    assert!(html.contains("Confirm delete"));
    assert!(html.contains("data-workspace-revert=\"wedit_mod\""));
    assert!(html.contains("data-workspace-revert=\"wedit_new\""));
}

#[test]
fn css_includes_compact_stacking_and_diff_viewer_styles() {
    assert!(APP_CSS.contains(".workspace-edit-pill + .workspace-edit-pill"));
    assert!(APP_CSS.contains(".workspace-edit-pill__confirm"));
    assert!(APP_CSS.contains(".workspace-edit-pill__fade"));
    assert!(APP_CSS.contains(".diff-modal__confirm"));
    assert!(APP_CSS.contains(".diff-col--split-code"));
    assert!(APP_CSS.contains(".diff-table--split"));
    assert!(APP_CSS.contains(".diff-hl--add"));
    assert!(APP_CSS.contains(".diff-hl--del"));
    assert!(APP_CSS.contains(".diff__dialog"));
    let diff_dialog_rule = APP_CSS
        .split(".diff__dialog:modal {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("diff__dialog:modal rule");
    assert!(diff_dialog_rule.contains("var(--mc-split-width)"));
    assert!(diff_dialog_rule.contains("var(--mc-split-height)"));
    assert!(diff_dialog_rule.contains(
        "margin: var(--mc-split-gap) var(--mc-split-gap) var(--mc-split-gap) var(--mc-split-left)"
    ));
    assert!(!APP_CSS.contains("data-diff-fullscreen"));
    let scroll_rule = APP_CSS
        .split(".workspace-edit-pill__scroll {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("workspace-edit-pill__scroll rule");
    assert!(
        scroll_rule.contains("overflow: hidden"),
        "inline diff card must not create an inner scrollbar: {scroll_rule}"
    );
    assert!(
        !scroll_rule.contains("overflow-y: auto"),
        "inline diff card must not trap vertical scroll: {scroll_rule}"
    );
}
