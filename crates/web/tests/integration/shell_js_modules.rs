//! Structural rules of the browser bundle: the script animates and patches server facts, it
//! never invents them.
//!
//! The bundle is plain JavaScript checked by token rules here (tests stay 100% Rust); each rule
//! names the module that owns a capability so a new module cannot quietly take it over.

use std::collections::BTreeSet;

use krewos_events::Presence;
use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{
    CircleSummary, ComposerSkillView, CosmosView, DraftView, LiveTurnView, MessageAttachmentView,
    PermissionApprovalCardView, PresenceView, ShellBootstrap, TranscriptRole, TranscriptRow,
    UiNotice, VaultRequestItemView, VaultSecretRequestView, WhisperView, WorkspaceEditPillView,
};
use krewos_web::cosmos::cosmos_html;
use krewos_web::persona::{Hue, Persona};
use krewos_web::shell_progressive::{SHELL_JS_MODULES, SHELL_PROGRESSIVE_JS};

fn module(name: &str) -> &'static str {
    SHELL_JS_MODULES
        .iter()
        .find(|(file, _)| file.starts_with(name))
        .map(|(_, src)| *src)
        .unwrap_or_else(|| panic!("module {name}"))
}

/// Modules containing `needle`, by file name.
fn owners(needle: &str) -> Vec<&'static str> {
    SHELL_JS_MODULES
        .iter()
        .filter(|(_, src)| src.contains(needle))
        .map(|(file, _)| *file)
        .collect()
}

#[test]
fn bundle_is_the_ordered_concatenation_of_its_modules() {
    let names: Vec<&str> = SHELL_JS_MODULES.iter().map(|(n, _)| *n).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
    assert_eq!(names.first(), Some(&"00_prelude.js"));
    assert_eq!(names.last(), Some(&"99_boot.js"));
    let joined: String = SHELL_JS_MODULES.iter().map(|(_, src)| *src).collect();
    assert!(
        SHELL_PROGRESSIVE_JS.len() < joined.len(),
        "served bundle must be smaller than raw concatenated source modules"
    );
    assert!(SHELL_PROGRESSIVE_JS.starts_with("(function () {"));
    assert!(SHELL_PROGRESSIVE_JS.trim_end().ends_with("})();"));
    assert!(
        SHELL_PROGRESSIVE_JS.contains("Waiting for output…"),
        "build.rs bundler must preserve multi-byte UTF-8 string literals without mojibake"
    );
}

#[test]
fn served_bundle_obfuscates_glsl_shaders_and_uniforms() {
    for secret_shader_token in [
        "SKY_VERTEX",
        "SKY_FRAGMENT",
        "BODY_VERTEX",
        "BODY_STAR_FRAGMENT",
        "BODY_RINGED_FRAGMENT",
        "BODY_GAS_FRAGMENT",
        "BODY_ROCKY_FRAGMENT",
        "BODY_MOON_FRAGMENT",
        "GLSL_BODY_UNIFORMS",
        "GLSL_BODY_CORE_EXT",
        "GLSL_BODY_VORONOI",
        "GLSL_BODY_RIDGED_FAST",
        "GLSL_BODY_PLANET_COMMON",
        "ASTEROID_VERTEX",
        "ASTEROID_FRAGMENT",
        "PETROVA_VERTEX",
        "PETROVA_FRAGMENT",
        "uWarmth",
        "uBodyType",
        "uPetrovaContactA",
        "uPetrovaContactB",
        "uPlanetDirAngle",
        "aOrbit",
        "vWakeVis",
        "vLocalAlbedo",
        "continentBase",
        "craterRim",
        "craterBowl",
        "greatSpot",
        "zonalProfile",
        "polarHood",
        "sigmaCassini",
        "attenMacro",
        "troposphericGlow",
        "uStateMix",
        "airglowMix",
        "evalDiamondEclipse",
        "evalVocalAirglow",
        "evalNoctilucentDream",
        "evalGeomagneticStorm",
    ] {
        assert!(
            !SHELL_PROGRESSIVE_JS.contains(secret_shader_token),
            "served SHELL_PROGRESSIVE_JS leaked shader identifier: {secret_shader_token}"
        );
    }
    assert!(
        SHELL_PROGRESSIVE_JS.contains("const _S0=\"")
            && SHELL_PROGRESSIVE_JS.contains("const _S17=\"")
            && SHELL_PROGRESSIVE_JS.contains("const _S21=\"")
            && SHELL_PROGRESSIVE_JS.contains("_u0")
            && SHELL_PROGRESSIVE_JS.contains("_v0"),
        "served SHELL_PROGRESSIVE_JS must contain obfuscated shader constants and uniform/varying identifiers"
    );

    // Also verify via Node's V8 parser (`vm.Script`) that the minified/obfuscated bundle is 100% valid JS.
    if let Ok(mut child) = std::process::Command::new("node")
        .arg("-e")
        .arg("const fs=require('fs'),vm=require('vm');new vm.Script(fs.readFileSync(0,'utf8'));")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(SHELL_PROGRESSIVE_JS.as_bytes())
            .expect("write bundle");
        let out = child.wait_with_output().expect("wait node");
        assert!(
            out.status.success(),
            "obfuscated SHELL_PROGRESSIVE_JS failed V8 syntax validation:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn prelude_opens_the_scope_that_boot_closes() {
    assert!(module("00_prelude").contains("(function () {"));
    assert!(module("00_prelude").contains("\"use strict\";"));
    assert!(module("99_boot").trim_end().ends_with("})();"));
    for (open, close) in [('{', '}'), ('(', ')'), ('[', ']')] {
        assert_eq!(
            SHELL_PROGRESSIVE_JS.matches(open).count(),
            SHELL_PROGRESSIVE_JS.matches(close).count(),
            "{open}{close} balanced"
        );
    }
}

#[test]
fn network_and_event_source_each_have_one_owner() {
    assert_eq!(owners("fetch("), ["20_api.js"]);
    assert_eq!(owners("EventSource"), ["30_events.js"]);
    assert_eq!(
        owners("innerHTML"),
        ["20_api.js"],
        "HTML only from /ui/* responses"
    );
    for forbidden in [
        "eval(",
        "new Function",
        "document.write",
        "outerHTML",
        "insertAdjacentHTML",
    ] {
        assert!(owners(forbidden).is_empty(), "{forbidden}");
    }
    assert!(
        !SHELL_PROGRESSIVE_JS.contains("http://") && !SHELL_PROGRESSIVE_JS.contains("https://"),
        "no external origins"
    );
}

#[test]
fn script_never_spells_a_presence_state() {
    for presence in Presence::ALL {
        let state = presence.as_str();
        for quoted in [
            format!("\"{state}\""),
            format!("'{state}'"),
            format!("`{state}`"),
        ] {
            assert!(
                !SHELL_PROGRESSIVE_JS.contains(&quoted),
                "presence literal {quoted}: labels and states come from the server"
            );
        }
    }
    for raw_event in ["agent.status", "tool.start", "tool.refused"] {
        assert!(
            !SHELL_PROGRESSIVE_JS.contains(raw_event),
            "{raw_event}: only presence.changed drives state"
        );
    }
}

#[test]
fn presence_is_written_by_one_module_without_timers() {
    assert_eq!(owners("data-agent-state"), ["40_presence.js"]);
    let presence = module("40_presence");
    for timer in ["setTimeout", "setInterval", "requestAnimationFrame"] {
        assert!(!presence.contains(timer), "{timer} in presence");
    }
    assert!(presence.contains("presence.changed"));
}

#[test]
fn conversation_transcript_pins_to_end_when_a_view_loads() {
    // Behavior is driven in tests/stream_pin_harness.mjs; here, who pins and when.
    let stream = module("70_stream");
    assert!(stream.contains("function pinStream"));
    assert!(stream.contains("ResizeObserver"));
    let nav = module("60_constellation");
    assert!(nav.contains("pinStream()"));
    assert!(nav.contains("\"intimate\"") && nav.contains("\"circle\""));
    assert!(module("99_boot").contains("pinStream()"));
    assert!(
        module("80_souffle").contains("pinStream()"),
        "sending pins the end"
    );
    assert_eq!(
        owners("data-stream-scrolled"),
        ["70_stream.js"],
        "one module marks the stream as scrolled"
    );
    assert_eq!(
        owners("data-stream-latest"),
        ["70_stream.js"],
        "one module owns the jump-to-latest control"
    );
    assert_eq!(
        owners("data-utterance-copy"),
        ["70_stream.js"],
        "one module owns the utterance copy control"
    );
    assert_eq!(
        owners("data-code-copy"),
        ["70_stream.js"],
        "one module owns the code block copy control"
    );
    assert_eq!(
        owners("data-utterance-markdown"),
        ["70_stream.js"],
        "one module reads the utterance markdown for copying"
    );
}

#[test]
fn switching_to_a_conversation_focuses_the_composer_message_at_the_end_of_any_draft() {
    let core = module("10_core");
    assert!(
        core.contains("function focusComposerMessage()")
            && core.contains("setSelectionRange(end, end)"),
        "10_core.js must define focusComposerMessage() and place the caret at the end of any draft"
    );
    assert!(
        module("99_boot").contains("focusComposerMessage()"),
        "boot must focus the composer when loading a conversation view"
    );
    assert!(
        module("60_constellation").contains("focusComposerMessage()"),
        "navigation must focus the composer when entering or refreshing a conversation view"
    );
    for panel_module in [
        "72_lightbox",
        "85_genesis",
        "90_circles",
        "92_workspace",
        "93_browser",
        "94_routines",
        "95_vault",
        "96_terminal",
        "97_permissions",
        "98_diff",
    ] {
        let src = module(panel_module);
        assert!(
            src.contains("focusComposerMessage"),
            "{panel_module} must restore focus to the conversation composer when closing"
        );
    }
}

#[test]
fn composer_draft_persistence_and_cleanup_ownership() {
    assert_eq!(
        owners("COMPOSER_DRAFT_STORAGE_PREFIX"),
        ["78_composer_attachments.js"],
        "78_composer_attachments.js must own composer draft storage"
    );
    let attachments = module("78_composer_attachments");
    assert!(
        attachments.contains("function composerRestoreSavedDraft(")
            && attachments.contains("function composerFlushOpenDraft(")
            && attachments.contains("function composerRestoreDraftToConversation(")
            && attachments.contains("function clearComposerDraftForAgent(")
            && attachments.contains("function clearComposerDraftForCircle(")
            && attachments.contains("function clearAllComposerDrafts(")
            && attachments.contains("function pruneOrphanedComposerDrafts("),
        "78_composer_attachments.js must define draft persistence, flush, restore, and cleanup helpers"
    );

    let constellation = module("60_constellation");
    let navigate_body = constellation
        .split("async function navigate(")
        .nth(1)
        .expect("60_constellation.js must define async function navigate");
    let flush_pos = navigate_body
        .find("composerFlushOpenDraft")
        .expect("60_constellation.js navigate must call composerFlushOpenDraft");
    let morph_pos = navigate_body
        .find("morphCosmos(root, fresh);")
        .expect("60_constellation.js navigate must call morphCosmos");
    assert!(
        flush_pos < morph_pos,
        "navigate() must flush the open composer draft before morphCosmos replaces the DOM"
    );
    let restore_pos = navigate_body
        .find("composerRestoreSavedDraft")
        .expect("60_constellation.js navigate must call composerRestoreSavedDraft");
    let focus_pos = navigate_body
        .find("focusComposerMessage()")
        .expect("60_constellation.js navigate must call focusComposerMessage()");
    assert!(
        restore_pos > morph_pos && restore_pos < focus_pos,
        "navigate() must restore the saved draft after morphCosmos and before focusComposerMessage()"
    );

    let souffle = module("80_souffle");
    assert!(
        souffle.contains("composerSaveDraftText"),
        "80_souffle.js must persist completed slash-skill drafts"
    );
    assert!(
        souffle.contains("composerRestoreDraftToConversation"),
        "80_souffle.js must restore refused drafts to their originating conversation when switched away"
    );

    assert!(
        module("85_genesis").contains("clearComposerDraftForAgent"),
        "85_genesis.js must clear the agent draft when an agent is deleted"
    );
    assert!(
        module("90_circles").contains("clearComposerDraftForCircle"),
        "90_circles.js must clear the circle draft when a circle is deleted"
    );
}

#[test]
fn field_view_takes_no_deltas() {
    // The field shows no transcript, so a streamed draft there would vanish once persisted.
    let stream = module("70_stream");
    let body = |name: &str| {
        stream
            .split(&format!("function {name}("))
            .nth(1)
            .and_then(|rest| rest.split("\n  }\n").next())
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(
        body("deltaBelongsHere").contains("belongsHere(event.conversation_id, event.thread_id)")
    );
    let guard = body("belongsHere");
    assert!(guard.contains("if (!agent) return false;"), "{guard}");
}

#[test]
fn murmurs_are_refreshed_with_the_stream_and_stay_open() {
    assert!(
        owners("refreshWhispers").is_empty(),
        "no separate whisper lane"
    );
    assert!(
        owners("data-whisper-notes").is_empty(),
        "no separate whisper lane"
    );
    assert_eq!(owners("data-murmur-id"), ["70_stream.js"]);
    let stream = module("70_stream");
    assert!(
        stream.contains("to_agent_id"),
        "a sent whisper refreshes the stream"
    );
    assert!(
        stream.contains("[data-murmur][open]"),
        "murmurs the user opened stay open across refreshes"
    );
}

#[test]
fn identity_and_whispers_are_never_authored_by_the_script() {
    assert!(owners("data-agent-title").is_empty());
    assert!(owners("data-agent-description").is_empty());
    assert!(owners("createElementNS").is_empty(), "no client-built SVG");
    assert!(
        owners("\"path\"").is_empty(),
        "filaments only come from the server"
    );
    let writers: BTreeSet<&str> = owners("textContent =").into_iter().collect();
    let allowed: BTreeSet<&str> = [
        "40_presence.js",
        "62_orrery.js",
        "70_stream.js",
        "78_composer_attachments.js",
        "80_souffle.js",
    ]
    .into();
    assert!(
        writers.is_subset(&allowed),
        "text is written only for the live announcer, shader preloader telemetry, server deltas, and the user's own message: {writers:?}"
    );
    assert!(owners(".append(document.createTextNode").is_empty());
    assert!(
        !module("80_souffle").contains("data-assistant"),
        "the souffle previews only the user's own words"
    );
}

/// Every `data-*` name in the bundle.
fn data_attributes(js: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let bytes = js.as_bytes();
    let mut at = 0;
    while let Some(offset) = js[at..].find("data-") {
        let start = at + offset;
        let mut end = start + "data-".len();
        while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'-') {
            end += 1;
        }
        let name = js[start..end].trim_end_matches('-');
        if name.len() > "data-".len() {
            found.insert(name.to_string());
        }
        at = end;
    }
    found
}

/// Attributes the script itself sets for motion or its own preview; never facts.
const SCRIPT_OWNED: &[&str] = &[
    "data-chosen",
    "data-glow",
    "data-scripted",
    "data-lit",
    "data-pending",
    "data-uploading",
    "data-dropping",
    "data-composer-sending",
    "data-composer-notice",
    "data-stream-scrolled",
    "data-loading-older",
    "data-ready",
    "data-label-hidden",
    "data-behind-camera",
    "data-settled",
    "data-copied",
    "data-tool-open",
    "data-optimized",
    "data-meridian-hover",
    "data-meridian-pointer",
    "data-window-blurred",
    "data-stage",
    "data-active",
];

fn rich_bootstrap() -> ShellBootstrap {
    let agent = |id: &str, name: &str| AgentListItem {
        id: id.into(),
        name: name.into(),
        title: "t".into(),
        description: "d".into(),
        persona: Persona::derived_from_seed(id),
    };
    let mut presence = std::collections::BTreeMap::new();
    presence.insert(
        "nova".to_string(),
        PresenceView {
            presence: Presence::Tool,
            tool_name: Some("memory_write".into()),
        },
    );
    ShellBootstrap {
        view: CosmosView::Circle("t1".into()),
        agents: vec![agent("nova", "Nova"), agent("rook", "Rook")],
        presence,
        live: vec![
            LiveTurnView {
                agent_id: "nova".into(),
                draft: None,
                tool_name: Some("memory_write".into()),
            },
            LiveTurnView {
                agent_id: "rook".into(),
                draft: Some(DraftView {
                    message_id: "m2".into(),
                    text: "Half".into(),
                }),
                tool_name: None,
            },
        ],
        circles: vec![CircleSummary {
            id: "t1".into(),
            title: String::new(),
            member_ids: vec!["nova".into(), "rook".into()],
        }],
        transcript: vec![
            TranscriptRow {
                id: "m0".into(),
                role: TranscriptRole::User,
                body: "hi".into(),
                agent_id: None,
                created_at: "0.000000000Z".into(),
                turn_status: None,
                attachments: vec![MessageAttachmentView {
                    id: "att_m0".into(),
                    mime: "image/png".into(),
                }],
            },
            TranscriptRow {
                id: "m1".into(),
                role: TranscriptRole::Assistant,
                body: "yo\n\n```sh\necho ok\n```".into(),
                agent_id: Some("nova".into()),
                created_at: "0.000000000Z".into(),
                turn_status: None,
                attachments: Vec::new(),
            },
            TranscriptRow {
                id: "m-upstream".into(),
                role: TranscriptRole::User,
                body: "lost".into(),
                agent_id: None,
                created_at: "2.000000000Z".into(),
                turn_status: Some("upstream_failed".into()),
                attachments: Vec::new(),
            },
        ],
        whispers: vec![WhisperView {
            id: "w1".into(),
            from_agent_id: "nova".into(),
            to_agent_id: "rook".into(),
            body: "psst".into(),
            created_at: "0.0Z".into(),
        }],
        notice: Some(UiNotice::TurnRejected),
        event_cursor: 0,
        older_cursor: Some("m0".into()),
        skills: vec![ComposerSkillView {
            id: "env-setup".into(),
            description: "Configure pod".into(),
            member_names: vec!["Nova".into()],
        }],
        active_routines_count: 1,
        running_routines_count: 0,
        routines_hue: Hue::try_from(42).ok(),
        pending_secret_requests: vec![VaultSecretRequestView {
            id: "vreq_1".into(),
            agent_id: "nova".into(),
            prompt: Some("Please provide API key".into()),
            items: vec![VaultRequestItemView {
                name: "STRIPE_API_KEY".into(),
                label: "Stripe Key".into(),
                description: Some("Read-only key".into()),
                required: true,
            }],
        }],
        vault_secrets_count: 1,
        pending_vault_requests_count: 1,
        vault_hue: Hue::try_from(42).ok(),
        active_thread_id: Some("t1".into()),
        pending_approval_requests: vec![PermissionApprovalCardView {
            id: "preq_1".into(),
            agent_id: "nova".into(),
            thread_id: "t1".into(),
            tool_name: "shell_exec".into(),
            vector: "shell".into(),
            risk_tier: "tier2_external".into(),
            rule_id: "baseline.shell.external".into(),
            reason: "External network command requires approval".into(),
            arguments_pretty: "{\"command\":\"gh pr list\"}".into(),
            description: Some("List open pull requests".into()),
            impact: "read_only".into(),
            diff_preview: Some("@@ -1 +1 @@\n+line".into()),
            origin_label: Some("Rook → Nova".into()),
            suggested_matcher: Some("gh *".into()),
            suggested_matchers: Vec::new(),
        }],
        pending_approvals_count: 1,
        permissions_hue: Hue::try_from(42).ok(),
        recent_workspace_edits: vec![WorkspaceEditPillView {
            id: "wedit_1".into(),
            agent_id: "nova".into(),
            path: "notes/plan.md".into(),
            operation: "modified".into(),
            added_lines: 3,
            removed_lines: 1,
            after_rev: "rev_1".into(),
            reversible: true,
            reverted: false,
            diff_preview: "@@ -1 +1,3 @@\n+updated".into(),
            structured_diff: None,
            created_at: "1790880852.500000000Z".into(),
        }],
        active_working_plans: vec![krewos_web::bootstrap::WorkingPlanView {
            agent_id: "nova".into(),
            objective: "Implement plan checklist".into(),
            constraints: vec!["Keep UI minimal".into()],
            steps: vec![krewos_web::bootstrap::WorkingPlanStepView {
                id: "s1".into(),
                title: "Wire /ui/plan".into(),
                status: "in_progress".into(),
                note: None,
            }],
            notes: String::new(),
            updated_at: "1790880853.000000000Z".into(),
        }],
    }
}

#[test]
fn every_data_attribute_the_script_reads_is_rendered_by_the_server() {
    let mut intimate = ShellBootstrap {
        view: CosmosView::Intimate("nova".into()),
        ..rich_bootstrap()
    };
    intimate.live[0].tool_name = Some("shell_exec".into());
    let field = ShellBootstrap {
        view: CosmosView::Field,
        ..rich_bootstrap()
    };
    let html = cosmos_html(&rich_bootstrap())
        + &cosmos_html(&intimate)
        + &cosmos_html(&field)
        + &cosmos_html(&ShellBootstrap::default())
        + &krewos_web::orrery::orrery_loader_html(180);
    let missing: Vec<String> = data_attributes(SHELL_PROGRESSIVE_JS)
        .into_iter()
        .filter(|name| !SCRIPT_OWNED.contains(&name.as_str()))
        .filter(|name| {
            // `name=` for valued attributes; `name ` / `name>` / `name/` for bare markers.
            ["=", " ", ">", "/"]
                .iter()
                .all(|end| !html.contains(&format!("{name}{end}")))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "script reads attributes SSR never renders: {missing:?}"
    );
}

#[test]
fn script_owned_motion_attributes_have_css() {
    let css = krewos_web::styles::APP_CSS;
    for name in [
        "data-glow",
        "data-pending",
        "data-ready",
        "data-label-hidden",
        "data-behind-camera",
        "data-copied",
    ] {
        assert!(css.contains(&format!("[{name}")), "{name} styled");
    }
}

#[test]
fn prefers_reduced_motion_is_bypassed_across_script_modules() {
    assert!(
        !SHELL_PROGRESSIVE_JS.contains("prefers-reduced-motion"),
        "served bundle must never query prefers-reduced-motion"
    );
    assert!(
        owners("prefers-reduced-motion").is_empty(),
        "no JS module should inspect prefers-reduced-motion"
    );
    assert!(
        owners("reducedMotion").is_empty(),
        "no JS module should gate animations on reducedMotion"
    );
}

#[test]
fn the_sky_is_loaded_by_one_module_from_the_path_the_server_names() {
    assert_eq!(owners("import("), ["62_orrery.js", "96_terminal.js"]);
    assert_eq!(owners("WebGLRenderer"), ["62_orrery.js"]);
    let orrery = module("62_orrery");
    assert!(orrery.contains("getAttribute(\"data-three-module\")"));
    assert!(
        orrery.contains("getContext(\"webgl2\""),
        "WebGL2 is strictly required before loading Three.js"
    );
    assert!(
        !orrery.contains("/vendor/"),
        "the module path is a server fact, not a script literal"
    );
    let terminal = module("96_terminal");
    assert!(terminal.contains("getAttribute(\"data-xterm-module\")"));
    assert!(
        !terminal.contains("/vendor/"),
        "xterm module paths are server facts, not script literals"
    );
    assert!(
        orrery.contains("webglcontextlost") && orrery.contains("failOrreryLoader"),
        "a lost or unavailable GPU context fails closed without any 2D fallback"
    );
    assert!(
        !module("85_genesis").contains("previewStructure")
            && !SHELL_PROGRESSIVE_JS.contains("data-ui-sigil-path")
            && !SHELL_PROGRESSIVE_JS.contains("data-genesis-preview"),
        "2D Genesis SVG preview fallback must be completely removed"
    );
}

#[test]
fn an_agent_at_work_is_a_server_line_the_stream_re_reads() {
    // Behavior is driven in tests/stream_harness.mjs; here, who owns the live line.
    assert!(
        !module("40_presence").contains("tool_name"),
        "the sigil only moves; the tool is named in the stream"
    );
    assert_eq!(owners("data-live-agent"), ["70_stream.js"]);
    let stream = module("70_stream");
    assert!(stream.contains("presence.changed"));
    assert!(
        !stream.contains("tool_name"),
        "the script never names the tool"
    );
    assert!(
        !SHELL_PROGRESSIVE_JS.contains("data-tool-run"),
        "tool runs live on the agent's live line"
    );
}

#[test]
fn the_sky_draws_in_the_theme_ink_and_never_adds_light() {
    let orrery = module("62_orrery");
    assert!(
        !orrery.contains("AdditiveBlending"),
        "additive glows read as flashy: the sky veils the night, it never adds light"
    );
    assert!(orrery.contains("THREE.NormalBlending"));
    assert!(orrery.contains("premultipliedAlpha: true"));
    assert!(
        orrery.contains("getPropertyValue(\"--ink\")"),
        "lines are drawn in the cosmos ink token"
    );
    assert!(
        krewos_web::styles::APP_CSS.contains("--ink:"),
        "the token the sky reads exists"
    );
}

#[test]
fn ringed_celestial_bodies_preserve_ansae_and_front_ring_contrast_in_conversation_views() {
    let orrery = module("62_orrery");
    let ringed_start = orrery
        .find("const BODY_RINGED_FRAGMENT")
        .expect("BODY_RINGED_FRAGMENT in 62_orrery.js");
    let ringed_end = orrery[ringed_start..]
        .find("const BODY_GAS_FRAGMENT")
        .expect("BODY_GAS_FRAGMENT after BODY_RINGED_FRAGMENT");
    let ringed = &orrery[ringed_start..ringed_start + ringed_end];
    assert!(
        ringed.contains("if (r2d > 1.68) discard;")
            && ringed.contains("float ringEdgeMask = 1.0 - smoothstep(1.62, 1.68, r2d);")
            && orrery.contains("float atmoEdgeMask = 1.0 - smoothstep(1.38, 1.54, r2d);"),
        "ringed planets must use a 1.68 billboard bound and separate atmospheric edge masking so outer ring ansae are never clipped"
    );
    assert!(
        ringed.contains("pow(max(-cosScatter, 0.0), 1.4)")
            && ringed.contains("vec3 frontRingHdr = mix(ringCol * 0.38, ringCol, ringPattern);")
            && ringed.contains("diskCol = mix(diskCol, frontRingHdr, ringOcc * sphereAlpha);"),
        "front rings in studio-lit conversation views must include opposition backscatter and ringlet contrast over the planet disc"
    );
}

#[test]
fn cosmos_orrery_enforces_adaptive_supersampling_analytic_ring_lod_and_crisp_label_anchoring() {
    let orrery = module("62_orrery");
    let constellation = module("60_constellation");
    let css = krewos_web::styles::APP_CSS;

    // 1. DPR cap at 1.5 without 1x supersampling, antialias: false, dynamic dprScale governor & physical-pixel skyCacheTarget
    assert!(
        orrery.contains("antialias: false")
            && orrery.contains("Math.min(window.devicePixelRatio || 1, 1.5)")
            && orrery.contains("dprScale")
            && orrery.contains("Math.round(width * dpr)")
            && orrery.contains("Math.round(height * dpr)"),
        "62_orrery.js must disable hardware MSAA, cap base DPR at 1.5 with dynamic dprScale governor, and size skyCacheTarget in physical device pixels"
    );

    // 2. Analytic frequency band-limiting (LOD) + 4-tap RGSS sub-pixel anti-aliasing on planetary rings
    for token in [
        "dpDx",
        "dpDy",
        "attenMacro",
        "attenMed",
        "attenFine",
        "sigmaCassini",
        "rgssOffset",
    ] {
        assert!(
            orrery.contains(token),
            "BODY_FRAGMENT in 62_orrery.js missing analytic ring LOD / 4-tap RGSS token: {token}"
        );
    }

    // 3. Pre-filtered Gaussian orbit lines & isotropic Euclidean limb / surface detail LOD
    assert!(
        orrery.contains("exp(-uLine * uLine * 2.35)")
            && orrery.contains("float aaWidth = max(drPx * 1.78, 0.006);")
            && orrery.contains("detailLod"),
        "62_orrery.js must use Gaussian pre-filtered orbit lines and distance-adaptive surface detailLod"
    );

    // 4. Even-integer --star-px and integer label offsets + antialiased Sora typography
    assert!(
        constellation.contains("Math.round(seen.px / 2) * 2")
            && constellation.contains("Math.round(shiftX)")
            && css.contains("--label-ring-gap: 5px;")
            && css.contains("-webkit-font-smoothing: antialiased;")
            && css.contains("text-rendering: geometricPrecision;"),
        "60_constellation.js and 20_cosmos.css must snap --star-px to even integers and apply crisp font smoothing"
    );
}

#[test]
fn telluric_celestial_bodies_render_multi_biome_continents_craters_polar_ice_and_volcanic_rifts() {
    let orrery = module("62_orrery");
    for token in [
        "uniform float uWarmth;",
        "rockyTilt",
        "continentBase",
        "craterRim",
        "craterBowl",
        "polarIce",
        "alpineSnow",
        "cloudShadow",
        "cloudGrad",
        "lavaGlow",
    ] {
        assert!(
            orrery.contains(token),
            "telluric world shader in 62_orrery.js missing expected token: {token}"
        );
    }
    assert!(
        !orrery.contains("float snow = smoothstep(0.64, 0.90, elev + abs(q.y) * 0.22)"),
        "telluric worlds must not place blotchy snow spots on equatorial ridges"
    );
}

#[test]
fn gas_giant_celestial_bodies_render_asymmetric_bands_great_vortex_polar_hood_and_3d_cloud_relief()
{
    let orrery = module("62_orrery");
    for token in [
        "gasSeedShift",
        "zonalProfile",
        "festoon",
        "greatSpot",
        "spotWall",
        "spotWake",
        "pearlOval",
        "polarHood",
        "polarVortex",
        "nPertGas",
        "gasReliefGrad",
        "cirrusSpec",
        "troposphericGlow",
    ] {
        assert!(
            orrery.contains(token),
            "gas giant shader in 62_orrery.js missing expected token: {token}"
        );
    }
    assert!(
        !orrery.contains(
            "float diskHazeWeight = isRocky ? (0.26 + 0.92 * fresnel) : (0.76 + 0.48 * fresnel);"
        ),
        "gas giants must not flood the disc centre with 0.76 jittered atmospheric haze"
    );
}

#[test]
fn sigil_presence_uses_astrophysical_raymarching_without_2d_dashed_ring_or_vertical_drop() {
    let orrery = module("62_orrery");
    let sigil = module("50_sigil");
    let stream = module("70_stream");
    for forbidden in [
        "cos(holdAng * 8.0)",
        "intimateStep",
        "COUNCIL_HEIGHT - body.workMix",
        "evalPolarAurora",
        "evalSubCloudStorm",
        "pulseWhisper",
        "bodiesMoving",
        "ringsMoving",
        "toolImpulse",
        "toolSustain",
        "speakBase",
    ] {
        assert!(
            !orrery.contains(forbidden),
            "legacy 2D dashed ring, vertical drop, dead stub, or rejected aurora/storm effect must be removed from 62_orrery.js: {forbidden}"
        );
    }
    for required in [
        "uniform vec4 uStateMix;",
        "uniform vec4 uAuxMix;",
        "airglowMix",
        "evalDiamondEclipse",
        "evalVocalAirglow",
        "evalNoctilucentDream",
        "evalGeomagneticStorm",
    ] {
        assert!(
            orrery.contains(required),
            "62_orrery.js missing astrophysical state shader token: {required}"
        );
    }
    assert!(
        !sigil.contains("message.delta")
            && sigil.contains("onEvent(\"dm.sent\"")
            && !sigil.contains("pulseWhisper")
            && !stream.contains("pulseWhisper"),
        "50_sigil.js must not pulse on message.delta and 50_sigil.js/70_stream.js must contain zero dead pulseWhisper calls"
    );
}

#[test]
fn login_sky_measures_untransformed_card_layout_and_tracks_card_resizes() {
    let orrery = module("62_orrery");
    assert!(
        orrery.contains("function measureLoginCard(")
            && orrery.contains("el.offsetHeight")
            && orrery.contains("el.offsetTop")
            && orrery.contains("measureLoginCard($(\".login__card\"))"),
        "62_orrery.js must read .login__card's untransformed CSS layout box so mc-birth scale: 0.6 never pulls the login Sun downward"
    );
    assert!(
        orrery.contains("ro.observe(loginCardTarget)") && orrery.contains("document.fonts"),
        "62_orrery.js must observe .login__card and font readiness so webfont swaps or login alerts keep the Sun aligned"
    );
}

#[test]
fn approval_card_command_grows_to_full_height_and_flags_operator_edits() {
    let permissions = module("97_permissions");
    let body = |name: &str| {
        permissions
            .split(&format!("function {name}("))
            .nth(1)
            .and_then(|rest| rest.split("\n  }\n").next())
            .unwrap_or_else(|| panic!("{name}"))
    };
    assert!(
        permissions.contains("CSS.supports(\"field-sizing\", \"content\")"),
        "native field-sizing is preferred over JS sizing"
    );
    let fit = body("fitApprovalArgs");
    assert!(
        fit.contains("scrollHeight") && fit.contains("style.height"),
        "fallback grows the textarea to its content height: {fit}"
    );
    let sync = body("syncApprovalImpactBadge");
    assert!(
        sync.contains("data-permission-initial-args")
            && sync.contains("editedBadge.hidden = !edited")
            && sync.contains("originalBadge.hidden = edited"),
        "editing the command swaps the impact badge for `Edited`: {sync}"
    );
    let changed = body("onApprovalArgsChanged");
    assert!(
        changed.contains("fitApprovalArgs(argsEl)")
            && changed.contains("syncApprovalGrantButtonVisibility(card)")
            && changed.contains("syncApprovalImpactBadge(card)"),
        "{changed}"
    );
    assert!(
        permissions.contains("MutationObserver") && permissions.contains("fitAllApprovalArgs()"),
        "cards inserted by stream refreshes are sized on arrival"
    );
    // Editing still flows to the approve API.
    assert!(permissions.contains("edited_command: editedCommand"));
}

#[test]
fn enter_approves_once_from_the_card_and_arriving_cards_take_an_idle_keyboard() {
    let permissions = module("97_permissions");
    let body = |name: &str| {
        permissions
            .split(&format!("function {name}("))
            .nth(1)
            .and_then(|rest| rest.split("\n  }\n").next())
            .unwrap_or_else(|| panic!("{name}"))
    };
    let keydown = body("onApprovalArgsKeydown");
    assert!(
        keydown.contains("event.key !== \"Enter\"")
            && keydown.contains("event.shiftKey")
            && keydown.contains("event.isComposing")
            && keydown.contains("[data-permission-approval-args]")
            && keydown.contains("event.preventDefault()")
            && keydown.contains("resolveApprovalCard(approveOnceBtn, \"once\")"),
        "Enter in the command approves once, Shift+Enter and IME composition keep typing: {keydown}"
    );
    assert!(permissions.contains("document.addEventListener(\"keydown\", onApprovalArgsKeydown)"));

    let arrive = body("focusArrivingApprovalCard");
    assert!(
        arrive.contains("autoFocusedApprovals.has(id)")
            && arrive.contains("isWindowReadyForApprovalFocus()")
            && arrive.contains("composer.value.trim() !== \"\"")
            && arrive.contains("isOperatorTypingElsewhere(active, composer)")
            && arrive.contains("modalOpen()")
            && arrive.contains("autoFocusedApprovals.add(id)")
            && arrive.contains("approveOnceBtn.focus("),
        "a new card takes focus once while the window is active (recording id only when focused), never while the operator is typing elsewhere: {arrive}"
    );
    let core = module("10_core");
    assert!(
        core.contains("pendingApprovalApproveButton()"),
        "focusComposerMessage() must defer to a waiting Approve once card while the composer is empty"
    );

    let resolve = body("resolveApprovalCard");
    assert!(
        resolve.contains("const hadFocus = card.contains(document.activeElement)")
            && resolve.contains("focusComposerMessage()"),
        "resolving an approval card hands focus to the next waiting card or back to the composer"
    );
}

#[test]
fn constellation_morph_invalidates_orbit_cache_and_reprojects_synchronously() {
    let constellation = module("60_constellation");
    let morph_body = constellation
        .split("function morphConstellation(")
        .nth(1)
        .and_then(|rest| rest.split("\n  }\n").next())
        .expect("morphConstellation in 60_constellation.js");
    assert!(
        morph_body.contains("invalidateOrbitPlacement()")
            && morph_body.contains("labelWidths.delete(existing)"),
        "morphConstellation must invalidate placeOrbits memoization and cached label widths when overwriting .star inline styles: {morph_body}"
    );

    let nav_body = constellation
        .split("async function navigate(")
        .nth(1)
        .and_then(|rest| rest.split("\n  }\n").next())
        .expect("navigate in 60_constellation.js");
    assert!(
        nav_body.contains("placeOrbits(orbitSeconds,") && nav_body.contains("sky.paint("),
        "navigate() must synchronously paint and re-project star coordinates so error notices (showRejection) and unfocused refreshes never strand agent labels at SSR --y: 50%: {nav_body}"
    );

    let orrery = module("62_orrery");
    assert!(
        orrery.contains("if (!(dt > 0))")
            && orrery.contains("return { value, vel };")
            && orrery.contains("scratch.z > 1"),
        "62_orrery.js must preserve spring continuity when dt == 0 and guard behind-camera NDC inversion (scratch.z > 1)"
    );
}

#[test]
fn dialog_backdrop_guard_covers_all_modals_and_panels() {
    let core = module("10_core");
    for symbol in [
        "function wireDialogBackdropGuard(",
        "function isDialogBackdropClick(",
        "function isDialogPointerDragging(",
        "function dialogBackdropPressPoint(",
    ] {
        assert!(
            core.contains(symbol),
            "10_core.js must define shared backdrop-click guard helper: {symbol}"
        );
    }
    assert!(
        module("99_boot").contains("wireDialogBackdropGuard()"),
        "99_boot.js must initialize wireDialogBackdropGuard() on boot"
    );
    for panel_module in [
        "72_lightbox",
        "85_genesis",
        "90_circles",
        "92_workspace",
        "93_browser",
        "94_routines",
        "95_vault",
        "96_terminal",
        "97_permissions",
        "98_diff",
    ] {
        let src = module(panel_module);
        assert!(
            src.contains("isDialogBackdropClick("),
            "{panel_module} must validate backdrop clicks via isDialogBackdropClick()"
        );
    }
}

#[test]
fn node_dialog_backdrop_guard_harness_executes_production_js() {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let harness = manifest.join("tests/dialog_backdrop_guard_harness.mjs");
    let output = match std::process::Command::new("node")
        .arg(&harness)
        .current_dir(&manifest)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "SKIP node_dialog_backdrop_guard_harness_executes_production_js: `node` not found ({error})"
            );
            return;
        }
        Err(error) => panic!("failed to spawn node for dialog backdrop guard harness: {error}"),
    };
    assert!(
        output.status.success(),
        "dialog backdrop guard harness failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn is_js_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_js_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn can_start_js_regex(last_sig: u8, last_word: &[u8]) -> bool {
    if last_sig == 0 {
        return true;
    }
    if matches!(
        last_sig,
        b'=' | b'('
            | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'!'
            | b'&'
            | b'|'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'~'
            | b'^'
            | b'<'
            | b'>'
    ) {
        return true;
    }
    matches!(
        last_word,
        b"return"
            | b"throw"
            | b"case"
            | b"in"
            | b"of"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"yield"
            | b"await"
    )
}

/// Strip comments, strings, regexes, and template literal text while preserving line numbers
/// and `${...}` template interpolation expressions.
fn strip_js_non_code(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut last_sig: u8 = 0;
    let mut last_word: &[u8] = b"";
    let mut tpl_braces: Vec<usize> = Vec::new();

    let push_blank = |out: &mut String, b: u8| {
        out.push(if b == b'\n' { '\n' } else { ' ' });
    };

    let consume_template_body = |i: &mut usize,
                                 out: &mut String,
                                 tpl_braces: &mut Vec<usize>,
                                 last_sig: &mut u8,
                                 last_word: &mut &[u8]| {
        while *i < bytes.len() {
            if bytes[*i] == b'\\' && *i + 1 < bytes.len() {
                push_blank(out, bytes[*i]);
                push_blank(out, bytes[*i + 1]);
                *i += 2;
                continue;
            }
            if bytes[*i] == b'$' && *i + 1 < bytes.len() && bytes[*i + 1] == b'{' {
                out.push_str("  ");
                *i += 2;
                tpl_braces.push(0);
                *last_sig = b'{';
                *last_word = b"";
                return;
            }
            if bytes[*i] == b'`' {
                out.push(' ');
                *i += 1;
                *last_sig = b'`';
                *last_word = b"";
                return;
            }
            push_blank(out, bytes[*i]);
            *i += 1;
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        let next = bytes.get(i + 1).copied().unwrap_or(0);
        if b == b'/' && next == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if b == b'/' && next == b'*' {
            out.push_str("  ");
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                push_blank(&mut out, bytes[i]);
                i += 1;
            }
            for _ in 0..2 {
                if i < bytes.len() {
                    push_blank(&mut out, bytes[i]);
                    i += 1;
                }
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            let quote = b;
            out.push(' ');
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    push_blank(&mut out, bytes[i]);
                    push_blank(&mut out, bytes[i + 1]);
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                push_blank(&mut out, c);
                i += 1;
                if c == quote {
                    break;
                }
            }
            last_sig = quote;
            last_word = b"";
            continue;
        }
        if b == b'`' {
            out.push(' ');
            i += 1;
            consume_template_body(
                &mut i,
                &mut out,
                &mut tpl_braces,
                &mut last_sig,
                &mut last_word,
            );
            continue;
        }
        if let Some(depth) = tpl_braces.last_mut() {
            if b == b'{' {
                *depth += 1;
                out.push('{');
                i += 1;
                last_sig = b'{';
                last_word = b"";
                continue;
            }
            if b == b'}' {
                if *depth == 0 {
                    tpl_braces.pop();
                    out.push(' ');
                    i += 1;
                    consume_template_body(
                        &mut i,
                        &mut out,
                        &mut tpl_braces,
                        &mut last_sig,
                        &mut last_word,
                    );
                    continue;
                }
                *depth -= 1;
                out.push('}');
                i += 1;
                last_sig = b'}';
                last_word = b"";
                continue;
            }
        }
        if b == b'/' && can_start_js_regex(last_sig, last_word) {
            out.push(' ');
            i += 1;
            let mut in_class = false;
            while i < bytes.len() && bytes[i] != b'\n' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push_str("  ");
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                out.push(' ');
                i += 1;
                if c == b'[' {
                    in_class = true;
                } else if c == b']' {
                    in_class = false;
                } else if c == b'/' && !in_class {
                    break;
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                out.push(' ');
                i += 1;
            }
            last_sig = b'/';
            last_word = b"";
            continue;
        }
        if is_js_ident_start(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &src[start..i];
            out.push_str(word);
            last_sig = bytes[i - 1];
            last_word = &bytes[start..i];
            continue;
        }
        out.push(if b.is_ascii() { b as char } else { ' ' });
        if !b.is_ascii_whitespace() {
            last_sig = b;
            last_word = b"";
        }
        i += 1;
    }
    out
}

fn collect_js_idents(slice: &str, out: &mut BTreeSet<String>) {
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if is_js_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                i += 1;
            }
            out.insert(slice[start..i].to_string());
        } else {
            i += 1;
        }
    }
}

fn collect_js_module_local_decls(clean: &str, out: &mut BTreeSet<String>) {
    let bytes = clean.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if is_js_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = &clean[start..i];
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            match word {
                "function" | "class" => {
                    if j < bytes.len() && is_js_ident_start(bytes[j]) {
                        let nstart = j;
                        j += 1;
                        while j < bytes.len() && is_js_ident_continue(bytes[j]) {
                            j += 1;
                        }
                        out.insert(clean[nstart..j].to_string());
                    }
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if word == "function" && j < bytes.len() && bytes[j] == b'(' {
                        let pstart = j + 1;
                        let mut pdepth = 1usize;
                        j += 1;
                        while j < bytes.len() && pdepth > 0 {
                            match bytes[j] {
                                b'(' => pdepth += 1,
                                b')' => pdepth -= 1,
                                _ => {}
                            }
                            j += 1;
                        }
                        if pdepth == 0 {
                            collect_js_idents(&clean[pstart..j - 1], out);
                        }
                    }
                }
                "catch" => {
                    if j < bytes.len() && bytes[j] == b'(' {
                        let pstart = j + 1;
                        if let Some(rel) = clean[pstart..].find(')') {
                            collect_js_idents(&clean[pstart..pstart + rel], out);
                        }
                    }
                }
                "const" | "let" | "var" => {
                    if j < bytes.len() && is_js_ident_start(bytes[j]) {
                        let nstart = j;
                        j += 1;
                        while j < bytes.len() && is_js_ident_continue(bytes[j]) {
                            j += 1;
                        }
                        out.insert(clean[nstart..j].to_string());
                    } else if j < bytes.len() && (bytes[j] == b'{' || bytes[j] == b'[') {
                        let open = bytes[j];
                        let close = if open == b'{' { b'}' } else { b']' };
                        let dstart = j + 1;
                        let mut ddepth = 1usize;
                        j += 1;
                        while j < bytes.len() && ddepth > 0 {
                            if bytes[j] == open {
                                ddepth += 1;
                            } else if bytes[j] == close {
                                ddepth -= 1;
                            }
                            j += 1;
                        }
                        if ddepth == 0 {
                            collect_js_idents(&clean[dstart..j - 1], out);
                        }
                    }
                }
                _ => {
                    // Single-param arrow function: `param =>`
                    if j + 1 < bytes.len() && bytes[j] == b'=' && bytes[j + 1] == b'>' {
                        out.insert(word.to_string());
                    }
                }
            }
            continue;
        }
        // Parenthesized arrow function parameters: `(a, b) =>`
        if bytes[i] == b'(' {
            let pstart = i + 1;
            let mut j = pstart;
            let mut pdepth = 1usize;
            while j < bytes.len() && pdepth > 0 {
                match bytes[j] {
                    b'(' => pdepth += 1,
                    b')' => pdepth -= 1,
                    _ => {}
                }
                j += 1;
            }
            if pdepth == 0 {
                let mut k = j;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k + 1 < bytes.len() && bytes[k] == b'=' && bytes[k + 1] == b'>' {
                    collect_js_idents(&clean[pstart..j - 1], out);
                }
            }
        }
        i += 1;
    }
}

#[test]
fn all_cross_module_js_function_calls_resolve_in_bundle() {
    const GLOBALS: &[&str] = &[
        // JS keywords & operators that can precede `(`
        "if",
        "else",
        "for",
        "while",
        "do",
        "switch",
        "case",
        "return",
        "throw",
        "catch",
        "try",
        "finally",
        "new",
        "typeof",
        "void",
        "delete",
        "function",
        "async",
        "await",
        "class",
        "super",
        "import",
        "export",
        "with",
        "of",
        "in",
        "const",
        "let",
        "var",
        // Built-in JS & Web API constructors/functions
        "Boolean",
        "Number",
        "String",
        "Array",
        "Object",
        "Map",
        "Set",
        "WeakMap",
        "WeakSet",
        "Promise",
        "Error",
        "TypeError",
        "RangeError",
        "SyntaxError",
        "RegExp",
        "Date",
        "Math",
        "JSON",
        "Symbol",
        "BigInt",
        "Uint8Array",
        "Uint16Array",
        "Uint32Array",
        "Int32Array",
        "Float32Array",
        "Float64Array",
        "ArrayBuffer",
        "DataView",
        "TextEncoder",
        "TextDecoder",
        "URL",
        "URLSearchParams",
        "Headers",
        "Request",
        "Response",
        "FormData",
        "Blob",
        "File",
        "FileReader",
        "Image",
        "Event",
        "CustomEvent",
        "EventSource",
        "WebSocket",
        "AbortController",
        "MutationObserver",
        "ResizeObserver",
        "IntersectionObserver",
        "DOMParser",
        "fetch",
        "setTimeout",
        "clearTimeout",
        "setInterval",
        "clearInterval",
        "requestAnimationFrame",
        "cancelAnimationFrame",
        "queueMicrotask",
        "structuredClone",
        "atob",
        "btoa",
        "unescape",
        "escape",
        "encodeURIComponent",
        "decodeURIComponent",
        "encodeURI",
        "decodeURI",
        "isFinite",
        "isNaN",
        "parseFloat",
        "parseInt",
        "getComputedStyle",
        "matchMedia",
        "createImageBitmap",
        "requestIdleCallback",
        "cancelIdleCallback",
        "reportError",
    ];
    let globals: BTreeSet<&str> = GLOBALS.iter().copied().collect();

    // Pass 1: collect IIFE top-level bindings (brace depth == 1) across all modules in order.
    let mut top_level = BTreeSet::new();
    let mut depth = 0usize;
    let mut cleaned_modules: Vec<(&str, String)> = Vec::with_capacity(SHELL_JS_MODULES.len());
    for (file, src) in SHELL_JS_MODULES {
        let clean = strip_js_non_code(src);
        for line in clean.lines() {
            if depth == 1 {
                let trimmed = line.trim_start();
                let after_decl = trimmed
                    .strip_prefix("async function ")
                    .or_else(|| trimmed.strip_prefix("function "))
                    .or_else(|| trimmed.strip_prefix("const "))
                    .or_else(|| trimmed.strip_prefix("let "))
                    .or_else(|| trimmed.strip_prefix("var "))
                    .or_else(|| trimmed.strip_prefix("class "));
                if let Some(rest) = after_decl {
                    let rest = rest.trim_start();
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                        .collect();
                    if !name.is_empty() {
                        top_level.insert(name);
                    }
                }
            }
            for b in line.bytes() {
                if b == b'{' {
                    depth += 1;
                } else if b == b'}' {
                    depth = depth.saturating_sub(1);
                }
            }
        }
        cleaned_modules.push((*file, clean));
    }

    // Pass 2: verify every bare `ident(` call in every module resolves locally, at IIFE top level,
    // or to a standard JS/Web global. Catches dangling calls after deleting a helper (e.g. `gaze`).
    let mut unresolved = Vec::new();
    for (file, clean) in &cleaned_modules {
        let mut local_decls = BTreeSet::new();
        collect_js_module_local_decls(clean, &mut local_decls);
        for (line_idx, line) in clean.lines().enumerate() {
            let bytes = line.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                if !is_js_ident_start(bytes[i]) {
                    i += 1;
                    continue;
                }
                let start = i;
                i += 1;
                while i < bytes.len() && is_js_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &line[start..i];
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= bytes.len() || bytes[j] != b'(' {
                    continue;
                }
                // Ignore property calls (`obj.foo(`, `obj?.foo(`).
                let before = line[..start].trim_end();
                if before.ends_with('.') || before.ends_with("?.") {
                    continue;
                }
                // Ignore object/class method definitions (`foo(a, b) {`).
                let mut k = j + 1;
                let mut pdepth = 1usize;
                while k < bytes.len() && pdepth > 0 {
                    match bytes[k] {
                        b'(' => pdepth += 1,
                        b')' => pdepth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                if pdepth == 0 && line[k..].trim_start().starts_with('{') {
                    continue;
                }
                if !globals.contains(ident)
                    && !top_level.contains(ident)
                    && !local_decls.contains(ident)
                {
                    unresolved.push(format!("{file}:{}: {ident}(...)", line_idx + 1));
                }
            }
        }
    }

    assert!(
        unresolved.is_empty(),
        "unresolved bare function call(s) in SHELL_JS_MODULES:\n{}",
        unresolved.join("\n")
    );
}
