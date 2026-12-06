use krewos_events::Presence;
use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, CosmosView, PermissionApprovalCardView, PresenceView, ShellBootstrap,
    WorkspaceEditPillView,
};
use krewos_web::cosmos::{cosmos_html, stream_html};
use krewos_web::permissions::{
    PERMISSIONS_API_PATH, PermissionRuleRowView, PermissionsConsoleModel, PermissionsSimResultView,
    PermissionsSimulatorView, UI_PERMISSIONS_PATH, is_safe_web_one_click_grant_matcher,
    normalize_web_cmd_matcher, permissions_console_html,
};
use krewos_web::persona::{Hue, Persona};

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
fn cosmos_places_permissions_between_explorer_and_routines_and_keeps_meridian_quiet_at_rest() {
    let mut bootstrap = sample_bootstrap(CosmosView::Field);
    bootstrap.permissions_hue = Hue::try_from(42).ok();
    bootstrap.pending_approvals_count = 1;
    bootstrap.presence.insert(
        "nyx".to_string(),
        PresenceView {
            presence: Presence::AwaitingApproval,
            tool_name: None,
        },
    );
    let html = cosmos_html(&bootstrap);

    let explorer_pos = html
        .find("data-circles-workspace")
        .expect("Meridian must include Explorer station");
    let permissions_pos = html
        .find("data-circles-permissions")
        .expect("Meridian must include Permissions station");
    let routines_pos = html
        .find("data-circles-routines")
        .expect("Meridian must include Routines station");

    assert!(
        explorer_pos < permissions_pos && permissions_pos < routines_pos,
        "Permissions station must sit directly between Explorer and Routines in the Meridian"
    );
    assert!(
        html.contains("meridian__glyph--permissions"),
        "Permissions station must render PERMISSIONS_GLYPH"
    );
    assert!(
        html.contains("data-inscription=\"Permissions\""),
        "Permissions station must render Sora inscription"
    );
    assert!(
        html.contains("data-permissions-dialog")
            && !html.contains("data-permissions-fullscreen")
            && !html.contains("data-permissions-fullscreen-toggle")
            && html.contains(&format!(
                "data-permissions-ui-path=\"{UI_PERMISSIONS_PATH}\""
            ))
            && html.contains("data-permissions-console"),
        "main.cosmos must include the Frameless Split Permissions dialog and console without obsolete fullscreen controls"
    );
    assert!(
        !html.contains("data-composer-autonomy") && !html.contains("data-agent-posture"),
        "Auxiliary composer Plan/Standard/Boost and agent Observer/Standard selectors must be removed"
    );

    // Meridian Permissions station stays completely quiet at rest (approvals live on the agent planet & chat).
    assert_eq!(
        bootstrap.permissions_tool_activity(),
        (None, None),
        "Meridian Permissions station must remain quiet at rest"
    );
    let perm_button_slice = &html[permissions_pos..routines_pos];
    assert!(
        !perm_button_slice.contains("data-tool-state="),
        "Meridian Permissions button must not carry data-tool-state"
    );
}

#[test]
fn permissions_console_is_strictly_per_agent_tabless_and_unified_borderless_glass() {
    assert_eq!(normalize_web_cmd_matcher("git status"), "git status *");
    assert_eq!(
        normalize_web_cmd_matcher("git push origin prod*"),
        "git push origin prod*"
    );
    assert_eq!(normalize_web_cmd_matcher("*"), "*");

    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = PermissionsConsoleModel {
        active_scope: "agent:helios".into(),
        rules: vec![
            PermissionRuleRowView {
                id: Some("prule_1".into()),
                matcher: "cargo *".into(),
                decision: "allow".into(),
                is_root_wildcard: false,
                badge_label: None,
            },
            PermissionRuleRowView {
                id: Some("prule_2".into()),
                matcher: "git push origin prod*".into(),
                decision: "deny".into(),
                is_root_wildcard: false,
                badge_label: None,
            },
            PermissionRuleRowView::default(),
        ],
        simulator: PermissionsSimulatorView {
            input: "cargo test && curl https://api.example.com".into(),
            result: Some(PermissionsSimResultView {
                decision: "ask".into(),
                rule_id: "default.ask".into(),
                reason: "Requires approval by default (* → Ask).".into(),
                subcommands: vec![
                    ("cargo test".into(), "allow".into(), "rule.prule_1".into()),
                    (
                        "curl https://api.example.com".into(),
                        "ask".into(),
                        "default.ask".into(),
                    ),
                ],
            }),
        },
        notice: None,
    };

    let html = permissions_console_html(&bootstrap, &model);
    assert!(
        !html.contains("<span class=\"genesis__eyebrow\">Permissions</span>"),
        "Permissions header must omit the redundant uppercase 'Permissions' eyebrow so agent pills align with Terminal"
    );
    assert!(html.contains(&format!(
        "data-permissions-api-path=\"{PERMISSIONS_API_PATH}\""
    )));
    assert!(html.contains("data-permissions-scope=\"agent:helios\""));
    assert!(html.contains("data-permissions-scope=\"agent:nyx\""));
    assert!(!html.contains("data-permissions-fullscreen-toggle"));
    assert!(html.contains("data-permissions-sim-input"));
    assert!(html.contains("data-permissions-input-matcher"));
    assert!(html.contains("data-permissions-input-decision"));
    assert!(html.contains("data-permissions-add-decision=\"allow\""));
    assert!(html.contains("data-permissions-add-decision=\"ask\""));
    assert!(html.contains("data-permissions-add-decision=\"deny\""));
    assert!(html.contains("data-permissions-rule-set=\"allow\""));
    assert!(html.contains("data-permissions-rule-delete=\"prule_1\""));
    assert!(html.contains("permissions__verdict-dot"));
    assert!(html.contains("permissions__trail-slot"));
    assert!(html.contains("cargo *"));
    assert!(html.contains("git push origin prod*"));
    assert!(html.contains("All other shell commands"));
    assert!(
        !html.contains("<code class=\"permissions__cmd-pattern\">*</code>"),
        "Root fallback row must render `All other shell commands` cleanly without a floating `*` code prefix"
    );

    // Unified single-column top-to-bottom rhythm: Quick-Add row -> Rules list -> Bottom Simulator footer.
    let add_form_pos = html
        .find("data-permissions-rule-form")
        .expect("Quick-Add form");
    let rules_list_pos = html
        .find("data-permissions-rules-list")
        .expect("Rules list");
    let sim_form_pos = html
        .find("data-permissions-sim-form")
        .expect("Bottom Simulator form");
    assert!(
        add_form_pos < rules_list_pos && rules_list_pos < sim_form_pos,
        "Expected unified top-to-bottom band order: Quick-Add -> Rules list -> Bottom Simulator"
    );

    // Zero native <select>, zero pill-badge wrappers on cmd patterns, zero DEFAULT badge clutter, zero Global/sub-tabs.
    assert!(
        !html.contains("<select")
            && !html.contains("routines__skill-badge permissions__cmd-pattern")
            && !html.contains(">Default<")
            && !html.contains("data-permissions-scope=\"global\"")
            && !html.contains(">Global<")
            && !html.contains("Global veto")
            && !html.contains("data-permissions-tab")
            && !html.contains("data-permissions-panel=\"pending\"")
            && !html.contains("data-permissions-panel=\"audit\"")
            && !html.contains("Tier 0")
            && !html.contains("Padlocked")
            && !html.contains("data-permissions-sim-tool"),
        "Native <select>, command pill badges, DEFAULT badge, Global scope, and sub-tabs must all be absent"
    );

    let css = krewos_web::styles::APP_CSS;
    let perm_header_rule = css
        .split(".permissions__header {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".permissions__header rule");
    let perm_delete_rule = css
        .split(".permissions__delete-btn {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".permissions__delete-btn rule");
    assert!(
        css.contains(".permissions__console input[type=\"text\"].permissions__bare-input")
            && css.contains(".permissions__console .routines__filter-pill")
            && perm_header_rule.contains("height: 2.75rem;")
            && perm_header_rule.contains("padding: 0 0.75rem 0 0.85rem;")
            && perm_header_rule.contains("border-bottom: 1px solid var(--border-subtle);")
            && perm_delete_rule.contains("opacity: 0;")
            && perm_delete_rule.contains("pointer-events: none;")
            && !css.contains("border-style: dashed")
            && !css.contains("border-bottom: 1px solid rgb(232 235 247 / 0.05)"),
        "Permissions CSS must align its 2.75rem header with Terminal, hide row delete × at rest until hover/focus, neutralize base input boxes, prevent agent pill name truncation, and omit inter-row divider lines like Explorer/Vault"
    );
}

#[test]
fn stream_renders_clean_three_button_approval_card_without_global_or_note_field() {
    let mut bootstrap = sample_bootstrap(CosmosView::Intimate("helios".into()));
    bootstrap.active_thread_id = Some("dm_helios".into());
    bootstrap.pending_approval_requests = vec![PermissionApprovalCardView {
        id: "preq_99".into(),
        agent_id: "helios".into(),
        thread_id: "dm_helios".into(),
        tool_name: "shell_exec".into(),
        vector: "shell".into(),
        risk_tier: "tier2_external_write".into(),
        rule_id: "default.ask".into(),
        reason: "Requires approval by default (* → Ask).".into(),
        arguments_pretty: "gh pr create --fill".into(),
        description: Some("Open a pull request for the current branch".into()),
        impact: "modifies".into(),
        diff_preview: None,
        origin_label: Some("Nyx → Helios".into()),
        suggested_matcher: Some("gh pr *".into()),
        suggested_matchers: Vec::new(),
    }];
    bootstrap.recent_workspace_edits = vec![WorkspaceEditPillView {
        id: "wedit_12".into(),
        agent_id: "helios".into(),
        path: "notes/plan.md".into(),
        operation: "modified".into(),
        added_lines: 12,
        removed_lines: 3,
        after_rev: "rev_abc123".into(),
        reversible: true,
        reverted: false,
        diff_preview: "@@ -1,3 +1,12 @@\n+# Governed Write Plan".into(),
        structured_diff: None,
        created_at: "1790880853.100000000Z".into(),
    }];

    let stream = stream_html(&bootstrap);
    assert!(stream.contains("data-permission-approval-card"));
    assert!(stream.contains("data-permission-approval-id=\"preq_99\""));
    assert!(stream.contains("Nyx → Helios"));
    assert!(stream.contains("gh pr create --fill"));
    assert!(!stream.contains("{\"command\":"));
    assert!(
        stream.contains("Always allow &quot;gh pr *&quot;")
            || stream.contains("Always allow \"gh pr *\"")
    );
    assert!(stream.contains("data-permission-approve-once"));
    assert!(stream.contains("data-permission-approve-grant"));
    assert!(stream.contains("data-permission-reject"));

    assert!(
        !stream.contains("data-permission-grant-scope")
            && !stream.contains("global_permanent")
            && !stream.contains("data-permission-approval-note")
            && !stream.contains("Optional note if rejecting"),
        "Approval card must not render a Global scope selector or reject-note input"
    );

    assert!(stream.contains("data-workspace-edit-pill"));
    assert!(stream.contains("notes/plan.md"));
    assert!(stream.contains("+12"));
    assert!(stream.contains("-3"));
    assert!(stream.contains("data-workspace-revert=\"wedit_12\""));
    assert!(stream.contains("data-workspace-expected-rev=\"rev_abc123\""));
    let summary_end = stream.find("</summary>").expect("summary closing tag");
    let revert_btn_pos = stream
        .find("data-workspace-revert=\"wedit_12\"")
        .expect("revert button");
    assert!(
        revert_btn_pos > summary_end,
        "Revert button must be rendered outside <summary> for valid HTML5 keyboard semantics"
    );

    // Unsafe matchers (`*`, `bash *`, `python3 *`, `c*`) must hide the 1-click Always allow button!
    for unsafe_matcher in [
        None,
        Some("*"),
        Some("bash *"),
        Some("python3 *"),
        Some("c* *"),
    ] {
        let mut unsafe_boot = sample_bootstrap(CosmosView::Intimate("helios".into()));
        unsafe_boot.active_thread_id = Some("dm_helios".into());
        unsafe_boot.pending_approval_requests = vec![PermissionApprovalCardView {
            id: "preq_unsafe".into(),
            agent_id: "helios".into(),
            thread_id: "dm_helios".into(),
            tool_name: "shell_exec".into(),
            vector: "shell".into(),
            risk_tier: "tier2_external".into(),
            rule_id: "default.ask".into(),
            reason: "Requires approval.".into(),
            arguments_pretty: "bash -c 'echo hi'".into(),
            description: None,
            impact: "read_only".into(),
            diff_preview: None,
            origin_label: None,
            suggested_matcher: unsafe_matcher.map(str::to_string),
            suggested_matchers: Vec::new(),
        }];
        let unsafe_html = stream_html(&unsafe_boot);
        let grant_idx = unsafe_html
            .find("data-permission-approve-grant")
            .expect("grant button attribute");
        let button_tag_end = unsafe_html[grant_idx..].find('>').expect("button tag end");
        let button_open_slice = &unsafe_html[grant_idx..grant_idx + button_tag_end];
        assert!(
            button_open_slice.contains("hidden"),
            "1-click Always allow button must be hidden for unsafe matcher {unsafe_matcher:?}: {button_open_slice}"
        );
    }
}

#[test]
fn approval_card_shows_impact_description_and_full_command_without_default_noise() {
    let command = "kubectl config get-contexts -o name | xargs -P 8 -I {} bash -c '\n  ctx=\"{}\"\n  helm --kube-context \"$ctx\" status tigera-operator -n tigera-operator\n'";
    let card = |impact: &str, description: Option<&str>, rule_id: &str, reason: &str| {
        let mut boot = sample_bootstrap(CosmosView::Intimate("helios".into()));
        boot.active_thread_id = Some("dm_helios".into());
        boot.pending_approval_requests = vec![PermissionApprovalCardView {
            id: "preq_impact".into(),
            agent_id: "helios".into(),
            thread_id: "dm_helios".into(),
            tool_name: "shell_exec".into(),
            vector: "shell".into(),
            risk_tier: "tier2_external_write".into(),
            rule_id: rule_id.into(),
            reason: reason.into(),
            arguments_pretty: command.into(),
            description: description.map(str::to_string),
            impact: impact.into(),
            diff_preview: None,
            origin_label: None,
            suggested_matcher: None,
            suggested_matchers: Vec::new(),
        }];
        stream_html(&boot)
    };

    let html = card(
        "read_only",
        Some("Check the Helm release status of tigera-operator on every cluster"),
        "default.ask",
        "Requires approval by default (* → Ask).",
    );
    assert!(html.contains("data-permission-impact=\"read_only\""));
    assert!(html.contains("Read-only"));
    assert!(html.contains("Check the Helm release status of tigera-operator on every cluster"));
    assert!(!html.contains("data-permission-description-missing"));
    assert!(
        !html.contains("Requires approval by default") && !html.contains("data-permission-reason"),
        "generic default `* → Ask` reason must not be shown"
    );
    assert!(
        !html.contains("editable before approval")
            && !html.contains("routines__skill-badge\">shell_exec"),
        "no editability label nor tool-name badge"
    );
    // Command stays editable, unlabeled, and is rendered in full.
    assert!(html.contains("data-permission-approval-args"));
    assert!(html.contains("aria-label=\"Shell command\""));
    assert!(html.contains("aria-keyshortcuts=\"Enter\""));
    assert!(html.contains("Approve once (Enter)"));
    assert!(html.contains("helm --kube-context"));
    // Hidden `Edited` badge is ready for the client to toggle.
    let edited_idx = html
        .find("data-permission-impact-edited")
        .expect("edited badge");
    let edited_tag_end = html[edited_idx..].find('>').expect("edited tag end");
    assert!(html[edited_idx..edited_idx + edited_tag_end].contains("hidden"));

    let modifies = card(
        "modifies",
        None,
        "default.ask",
        "Requires approval by default (* → Ask).",
    );
    assert!(modifies.contains("data-permission-impact=\"modifies\""));
    assert!(modifies.contains("Modifies"));
    assert!(modifies.contains("No description provided by the agent."));
    assert!(modifies.contains("data-permission-description-missing"));

    let unknown = card(
        "",
        Some("Run the deploy script"),
        "shell.unparsed_syntax",
        "Complex or unparsed shell syntax requires human review (compound `for` block requires human review).",
    );
    assert!(unknown.contains("data-permission-impact=\"unknown\""));
    assert!(unknown.contains("Unknown impact"));
    assert!(unknown.contains("data-permission-reason"));
    assert!(unknown.contains("Complex or unparsed shell syntax requires human review"));

    let css = krewos_web::styles::APP_CSS;
    let args_rule_start = css
        .find(".permissions-card__args {")
        .expect("permissions-card__args rule");
    let args_rule_end = css[args_rule_start..].find('}').expect("rule end") + args_rule_start;
    let args_rule = &css[args_rule_start..args_rule_end];
    assert!(
        args_rule.contains("overflow: hidden")
            && args_rule.contains("resize: none")
            && args_rule.contains("white-space: pre-wrap")
            && args_rule.contains("field-sizing: content")
            && !args_rule.contains("max-height"),
        "command block must grow to its full content without any scrollbar: {args_rule}"
    );
}

#[test]
fn web_one_click_grant_matcher_rejects_path_scripts_and_builtins() {
    assert!(is_safe_web_one_click_grant_matcher("kubectl version *"));
    assert!(is_safe_web_one_click_grant_matcher("command -v *"));
    assert!(is_safe_web_one_click_grant_matcher("command -V *"));
    assert!(is_safe_web_one_click_grant_matcher("[ *"));
    assert!(!is_safe_web_one_click_grant_matcher("command *"));
    assert!(!is_safe_web_one_click_grant_matcher("./deploy_verify.sh *"));
    assert!(!is_safe_web_one_click_grant_matcher("export *"));
    assert!(!is_safe_web_one_click_grant_matcher("enable *"));
    assert!(!is_safe_web_one_click_grant_matcher("bind *"));
    assert!(!is_safe_web_one_click_grant_matcher("fc *"));
    assert!(!is_safe_web_one_click_grant_matcher(": *"));
    assert!(!is_safe_web_one_click_grant_matcher("true *"));
    assert!(!is_safe_web_one_click_grant_matcher("false *"));
}

#[test]
fn approval_card_renders_multi_grant_rules_preview_and_hides_when_any_matcher_is_unsafe() {
    let mut boot = sample_bootstrap(CosmosView::Intimate("helios".into()));
    boot.active_thread_id = Some("dm_helios".into());
    boot.pending_approval_requests = vec![PermissionApprovalCardView {
        id: "preq_multi".into(),
        agent_id: "helios".into(),
        thread_id: "dm_helios".into(),
        tool_name: "shell_exec".into(),
        vector: "shell".into(),
        risk_tier: "tier2_external_write".into(),
        rule_id: "default.ask".into(),
        reason: "Requires approval by default (* → Ask).".into(),
        arguments_pretty: "pwd -P; for p in a b; do test -e \"$p\" || exit 2; done; command -v jq"
            .into(),
        description: Some("Read-only workspace check".into()),
        impact: "read_only".into(),
        diff_preview: None,
        origin_label: None,
        suggested_matcher: None,
        suggested_matchers: vec!["pwd *".into(), "test *".into(), "command -v *".into()],
    }];
    let html = stream_html(&boot);
    assert!(html.contains("Always allow 3 rules"));
    assert!(html.contains("data-permission-suggested-matchers=\"pwd *\ntest *\ncommand -v *\""));
    let preview_idx = html
        .find("data-permission-grant-preview")
        .expect("grant preview container");
    let preview_end = html[preview_idx..].find('>').expect("tag end");
    assert!(
        !html[preview_idx..preview_idx + preview_end].contains("hidden"),
        "multi-grant rules preview must be visible for 3 safe matchers"
    );
    assert!(html.contains("<code class=\"permissions-card__grant-rule\">pwd *</code>"));
    assert!(html.contains("<code class=\"permissions-card__grant-rule\">test *</code>"));
    assert!(html.contains("<code class=\"permissions-card__grant-rule\">command -v *</code>"));

    // Fail-closed: if ANY matcher in the list is unsafe (`bash *`), hide both button and preview!
    let mut unsafe_boot = sample_bootstrap(CosmosView::Intimate("helios".into()));
    unsafe_boot.active_thread_id = Some("dm_helios".into());
    unsafe_boot.pending_approval_requests = vec![PermissionApprovalCardView {
        id: "preq_multi_unsafe".into(),
        agent_id: "helios".into(),
        thread_id: "dm_helios".into(),
        tool_name: "shell_exec".into(),
        vector: "shell".into(),
        risk_tier: "tier2_external_write".into(),
        rule_id: "default.ask".into(),
        reason: "Requires approval.".into(),
        arguments_pretty: "pwd; bash deploy.sh".into(),
        description: None,
        impact: "unknown".into(),
        diff_preview: None,
        origin_label: None,
        suggested_matcher: None,
        suggested_matchers: vec!["pwd *".into(), "bash *".into()],
    }];
    let unsafe_html = stream_html(&unsafe_boot);
    let grant_idx = unsafe_html
        .find("data-permission-approve-grant")
        .expect("grant button");
    let grant_end = unsafe_html[grant_idx..].find('>').expect("tag end");
    assert!(
        unsafe_html[grant_idx..grant_idx + grant_end].contains("hidden"),
        "multi-grant button must stay hidden if any matcher is unsafe"
    );
}

#[test]
fn meridian_permissions_station_resets_default_button_pill_until_hovered_or_open() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains(".circles__permissions,\n.circles__logout-button")
            || css.contains(".circles__permissions,\r\n.circles__logout-button"),
        "expected `.circles__permissions` to share the borderless/transparent Meridian button reset with `.circles__vault` and `.circles__logout-button`"
    );
    assert!(
        css.contains(".circles__permissions:is(:hover, :focus-visible, [data-meridian-hover]) .meridian__glyph"),
        "expected `.circles__permissions` glyph hover/focus rule in 70_circles.css"
    );

    let (_, constellation_js) = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "60_constellation.js")
        .expect("60_constellation.js");
    assert!(
        constellation_js.contains("$(\"[data-permissions-dialog][open]\", root)")
            && constellation_js.contains(
                "$(\"[data-circles-permissions]\", root)?.setAttribute(\"data-tool-open\", \"\")"
            ),
        "expected morphCosmos to preserve `data-tool-open` on `[data-circles-permissions]` only while `[data-permissions-dialog][open]`"
    );
}

#[test]
fn permissions_console_renders_text_mode_multiline_quick_add() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let model = PermissionsConsoleModel {
        active_scope: "agent:helios".into(),
        rules: vec![
            PermissionRuleRowView {
                id: Some("prule_1".into()),
                matcher: "cargo *".into(),
                decision: "allow".into(),
                is_root_wildcard: false,
                badge_label: None,
            },
            PermissionRuleRowView {
                id: Some("prule_timed".into()),
                matcher: "docker ps *".into(),
                decision: "allow".into(),
                is_root_wildcard: false,
                badge_label: Some("45m grant".into()),
            },
            PermissionRuleRowView {
                id: Some("prule_2".into()),
                matcher: "git push origin prod*".into(),
                decision: "deny".into(),
                is_root_wildcard: false,
                badge_label: None,
            },
            PermissionRuleRowView::default(),
        ],
        simulator: PermissionsSimulatorView::default(),
        notice: None,
    };

    let html = permissions_console_html(&bootstrap, &model);
    assert!(
        html.contains("data-permissions-batch-path=\"/api/permissions/rules/batch\""),
        "console must expose batch API endpoint"
    );
    assert!(
        html.contains("data-permissions-mode-toggle"),
        "header must render List <-> Text mode toggle button"
    );
    assert!(
        html.contains("data-permissions-rules-scroll"),
        "scrollable rules container must carry data-permissions-rules-scroll for scroll preservation"
    );
    assert!(
        html.contains("data-permissions-text-panel")
            && html.contains("data-permissions-text-editor")
            && html.contains("data-permissions-text-save")
            && html.contains("data-permissions-text-cancel")
            && html.contains("data-permissions-discard-guard"),
        "console must include single-sheet Text editor panel and inline discard guard"
    );
    assert!(
        html.contains("allow cargo *\ndeny git push origin prod*\nask *"),
        "Text editor must prefill permanent rules in canonical `<effect> <matcher>` format while omitting timed grants: {html}"
    );
    assert!(
        !html.contains("allow docker ps *"),
        "Temporary timed grants (`45m grant`) must not be serialized into permanent Text editor rules"
    );

    let (_, permissions_js) = krewos_web::shell_progressive::SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "97_permissions.js")
        .expect("97_permissions.js");
    assert!(
        !permissions_js.contains("window.confirm") && !permissions_js.contains("confirm("),
        "97_permissions.js must never call native browser confirm()"
    );
}

#[test]
fn node_permissions_console_harness_executes_production_js() {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = match std::process::Command::new("node")
        .arg(manifest.join("tests/permissions_console_harness.mjs"))
        .current_dir(&manifest)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "SKIP node_permissions_console_harness_executes_production_js: `node` not found ({error})"
            );
            return;
        }
        Err(error) => panic!("failed to spawn node for permissions harness: {error}"),
    };
    assert!(
        output.status.success(),
        "permissions console harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn readonly_builtin_row_renders_ask_allow_above_root_and_serializes_in_text_mode() {
    use krewos_web::permissions::{
        format_web_permission_rules_text, parse_web_permission_rules_text,
    };

    assert_eq!(normalize_web_cmd_matcher("@read-only"), "@read-only");
    assert_eq!(normalize_web_cmd_matcher("@read-only *"), "@read-only");
    assert_eq!(normalize_web_cmd_matcher("@READ-ONLY"), "@read-only");
    assert!(
        parse_web_permission_rules_text("deny @read-only", "allow").is_err(),
        "deny @read-only must fail validation"
    );

    let bootstrap = sample_bootstrap(CosmosView::Field);
    let default_model = PermissionsConsoleModel {
        active_scope: "agent:helios".into(),
        rules: PermissionsConsoleModel::default_rules(),
        simulator: PermissionsSimulatorView::default(),
        notice: None,
    };
    let html = permissions_console_html(&bootstrap, &default_model);
    let ro_pos = html
        .find("Read-only shell commands")
        .expect("Read-only shell commands row");
    let root_pos = html
        .find("All other shell commands")
        .expect("All other shell commands row");
    assert!(
        ro_pos < root_pos,
        "Read-only shell commands must appear before All other shell commands"
    );
    let ro_li_start = html[..ro_pos].rfind("<li").expect("li start");
    let ro_li_end = html[ro_pos..].find("</li>").expect("li end") + ro_pos;
    let ro_li = &html[ro_li_start..ro_li_end];
    assert!(ro_li.contains("data-permissions-builtin"));
    assert!(!ro_li.contains("data-permissions-root"));
    assert!(ro_li.contains("data-permissions-matcher=\"@read-only\""));
    assert!(ro_li.contains("data-permissions-rule-set=\"ask\""));
    assert!(ro_li.contains("data-permissions-rule-set=\"allow\""));
    assert!(!ro_li.contains("data-permissions-rule-set=\"deny\""));
    assert!(
        html.contains("ask @read-only\nask *"),
        "default Text mode serialization must include ask @read-only before ask *"
    );

    let enabled_rules = vec![
        PermissionRuleRowView {
            id: Some("prule_ro".into()),
            matcher: "@read-only".into(),
            decision: "allow".into(),
            is_root_wildcard: false,
            badge_label: None,
        },
        PermissionRuleRowView::default(),
    ];
    assert_eq!(
        format_web_permission_rules_text(&enabled_rules),
        "allow @read-only\nask *"
    );
}
