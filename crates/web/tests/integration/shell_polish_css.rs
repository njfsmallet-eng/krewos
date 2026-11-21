//! Shell polish: homemade, tokenized, dark-only CSS with styled keyboard focus.

#[test]
fn scrollbars_are_hidden_but_scroll_areas_keep_overflow() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains("scrollbar-width: none") && css.contains("::-webkit-scrollbar"),
        "scrollbars must be invisible while overflow scrolling stays enabled"
    );
    assert!(
        css.contains(".stream {") && css.contains("overflow-y: auto"),
        "transcript lane must still scroll without visible scrollbars"
    );
}

#[test]
fn app_css_is_tokenized_dark_only_and_homemade() {
    let css = krewos_web::styles::APP_CSS;
    for token in [
        "--void",
        "--ink",
        "--ink-dim",
        "--glow",
        "--danger",
        "--line",
        "--panel",
    ] {
        assert!(css.contains(&format!("{token}:")), "token {token} defined");
    }
    assert!(css.contains(":root {"), "tokens on :root");
    assert!(
        !css.contains("prefers-color-scheme"),
        "one dark theme: nothing overrides the tokens"
    );
    assert!(css.contains(":focus-visible"), "keyboard focus is styled");
    for kit in ["tailwind", "daisyui", "bootstrap", "@import", "url(http"] {
        assert!(!css.contains(kit), "homemade CSS only: {kit}");
    }
}

#[test]
fn stream_bubbles_do_not_shrink_inside_scroll_lane() {
    let css = krewos_web::styles::APP_CSS;
    let stream = css
        .split(".stream {")
        .nth(1)
        .and_then(|tail| tail.split("\n\n").next())
        .expect(".stream block");
    assert!(
        css.contains(".stream > *") && css.contains("flex-shrink: 0"),
        "stream children must not shrink: {stream}"
    );
    assert!(
        css.contains("mc-utterance-in"),
        "persisted transcript lines should not replay mc-birth scale"
    );
}

#[test]
fn circle_grid_has_no_whisper_row() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        !css.contains("data-whispers-populated") && !css.contains("minmax(0, 9rem)"),
        "whispers live in the stream, not in a grid row of their own"
    );
}

#[test]
fn conversation_view_pins_stage_and_composer() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains(".cosmos[data-view=\"intimate\"]") && css.contains("100dvh"),
        "intimate view uses viewport height"
    );
    assert!(
        css.contains("--mc-sigil-size") && css.contains("--mc-stage-budget"),
        "conversation layout scales from viewport tokens"
    );
    assert!(
        css.contains(".cosmos[data-view=\"intimate\"] .constellation")
            && css.contains("transform: none"),
        "intimate stage keeps the full sigil in normal flow"
    );
    for view in ["intimate", "circle"] {
        assert!(
            css.contains(&format!(".cosmos[data-view=\"{view}\"] .field")),
            "{view} keeps the avatar stage"
        );
        assert!(
            css.contains(&format!(".cosmos[data-view=\"{view}\"] .stream"))
                && css.contains("overflow-y: auto"),
            "{view} transcript scrolls"
        );
        assert!(
            css.contains(&format!(".cosmos[data-view=\"{view}\"] .souffle")),
            "{view} composer stays in the grid"
        );
    }
}

#[test]
fn cosmos_always_pins_hub_left_with_bounded_width() {
    let css = krewos_web::styles::APP_CSS;
    assert!(css.contains("--mc-hub-width"), "hub column width token");
    let cosmos_block = css
        .split(".cosmos {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".cosmos block");
    assert!(
        cosmos_block.contains("grid-template-columns: var(--mc-hub-width) minmax(0, 1fr)")
            && cosmos_block.contains("max-width: none")
            && cosmos_block.contains("margin: 0")
            && cosmos_block.contains("min-height: 100dvh"),
        "meridian hub stays pinned on the left whether the crew is empty or populated: {cosmos_block}"
    );
    assert!(
        !cosmos_block.contains("align-items: start"),
        "grid align-items:start collapses the field (no in-flow children): {cosmos_block}"
    );
    let hub_circles = css
        .split(".cosmos .circles {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".cosmos .circles block");
    assert!(
        hub_circles.contains("grid-column: 1") && hub_circles.contains("grid-row: 1 / -1"),
        "hub spans the viewport beside the workspace from the very first agent: {hub_circles}"
    );
    let circles = css
        .split(".circles__link {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".circles__link rule");
    assert!(
        circles.contains("min-width: 0") && circles.contains("text-overflow: ellipsis"),
        "thread titles truncate inside the hub: {circles}"
    );
    let field_row = css
        .split(".cosmos[data-crew-empty=\"false\"][data-view=\"field\"] > .field")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("field view workspace row rule");
    assert!(
        field_row.contains("grid-row: 2") && field_row.contains("align-self: stretch"),
        "field stage must fill the tall grid row so absolute sigils have height: {field_row}"
    );
}

#[test]
fn empty_crew_cosmos_layout_centers_genesis_without_moving_meridian() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains(".cosmos[data-crew-empty=\"true\"]"),
        "first-visit layout hook"
    );
    assert!(
        css.contains(".cosmos[data-crew-empty=\"true\"] .field") && css.contains("display: none"),
        "hide the empty constellation stage"
    );
    let genesis = css
        .split(".cosmos[data-crew-empty=\"true\"] .genesis {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("empty crew genesis rule");
    assert!(
        genesis.contains("grid-row: 2") && genesis.contains("align-self: center"),
        "genesis sits in the workspace middle row: {genesis}"
    );
    assert!(
        genesis.contains("calc((100% - var(--mc-hub-width) - var(--mc-hub-gap) - 44rem) / 2)"),
        "genesis centres on the page despite the left meridian column: {genesis}"
    );
}

#[test]
fn cosmos_notice_centers_on_page_axis_and_centers_text() {
    let css = krewos_web::styles::APP_CSS;
    let notice = css
        .split("\n.notice {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".notice block");
    assert!(
        notice.contains("text-align: center") && notice.contains("width: fit-content"),
        ".notice must center its text and shrink-to-fit its content: {notice}"
    );
    let cosmos_notice = css
        .split(".cosmos > .notice {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".cosmos > .notice block");
    assert!(
        cosmos_notice.contains("grid-row: 1")
            && cosmos_notice.contains("justify-self: center")
            && cosmos_notice
                .contains("translate: calc(-0.5 * (var(--mc-hub-width) + var(--mc-hub-gap))) 0")
            && cosmos_notice.contains(
                "max-width: min(40rem, calc(100% - var(--mc-hub-width) - var(--mc-hub-gap)))"
            ),
        ".cosmos > .notice must compensate for the left meridian hub so its horizontal center aligns with the planet and modals across all views: {cosmos_notice}"
    );
}

#[test]
fn genesis_inline_dialog_overrides_ua_open_positioning() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains(".genesis__dialog[open]:not(:modal)"),
        "empty crew genesis must beat dialog:open absolute centering"
    );
    let rule = css
        .split(".genesis__dialog[open]:not(:modal)")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("genesis inline dialog rule");
    assert!(
        rule.contains("position: static"),
        "inline genesis dialog stays in document flow: {rule}"
    );
    assert!(
        rule.contains("inset: auto"),
        "reset UA inset on open non-modal dialog: {rule}"
    );
}

#[test]
fn circle_stage_reserves_room_below_avatars() {
    let css = krewos_web::styles::APP_CSS;
    let block = css
        .split(".cosmos[data-view=\"circle\"] {")
        .filter_map(|tail| tail.split('}').next())
        .find_map(|rule| rule.split("--mc-stage-meta:").nth(1))
        .and_then(|tail| tail.split(';').next())
        .expect("circle stage-meta token");
    // Smallest rem value in the declaration (plain length or clamp() minimum).
    let min_rem = block
        .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'r' || c == 'e' || c == 'm'))
        .filter_map(|part| part.strip_suffix("rem")?.parse::<f64>().ok())
        .fold(f64::INFINITY, f64::min);
    assert!(
        min_rem >= 3.5,
        "circle stage must fit the name + title under each sigil: {block}"
    );
    assert!(
        css.split(".cosmos[data-view=\"circle\"] .field {")
            .skip(1)
            .filter_map(|tail| tail.split('}').next())
            .any(|rule| rule.contains("margin-bottom")),
        "circle stage keeps a gap before whispers / transcript"
    );
}

#[test]
fn stream_top_dissolves_toward_the_stage_once_lines_hide_above() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains("@property --stream-fade"),
        "the fade depth is a registered length so it can transition"
    );
    let pinned = css
        .split(".stream:not([data-stream-scrolled]) {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("pinned bottom stream disables full-container alpha mask allocation");
    assert!(
        pinned.contains("mask-image: none"),
        "pinned stream must disable mask-image to avoid full-column offscreen mask compositing: {pinned}"
    );
    let scrolled = css
        .split(".stream[data-stream-scrolled] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("fade only once earlier lines hide above");
    assert!(scrolled.contains("--stream-fade:"), "{scrolled}");
    assert!(
        css.contains(
            "mask-image: linear-gradient(to bottom, transparent, #000 var(--stream-fade))"
        ),
        "the top edge of the stream fades out when scrolled"
    );
    let band = css
        .split(".stream[data-stream-scrolled]::before {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("lightweight top fade band without redundant backdrop-filter pass");
    for rule in [
        "position: sticky",
        "pointer-events: none",
        "margin-bottom: calc(",
    ] {
        assert!(band.contains(rule), "{rule} in {band}");
    }
    assert!(
        !band.contains("backdrop-filter:"),
        "stream top fade must not trigger a redundant per-frame backdrop-filter blur pass: {band}"
    );
    assert!(
        css.contains(
            ".stream > article[data-chat-turn]:not([data-live-agent]):not([data-pending]):not(:nth-last-child(-n + 6)):not(.utterance--failed) > .utterance__text {"
        ) && css.contains("content-visibility: auto")
            && css.contains("contain-intrinsic-size: auto 72px"),
        "settled stream utterance bodies must opt into content-visibility: auto virtualization without paint-clipping article.utterance actions or thread and while keeping the latest 6 items eager"
    );
    let pinned_anchor = css
        .split(".stream[data-stream-pinned] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("pinned stream disables CSS scroll anchoring");
    assert!(
        pinned_anchor.contains("overflow-anchor: none"),
        "pinned stream must disable overflow-anchor so content-visibility intrinsic-size resolution cannot pull scrollTop upward: {pinned_anchor}"
    );
    assert!(
        css.contains("html[data-window-blurred]") && css.contains("animation-play-state: paused"),
        "unfocused windows must pause infinite CSS @keyframes animations"
    );
    for signature in [".souffle__skills:not([hidden]) {", ".login__card {"] {
        assert!(
            css.split(signature)
                .nth(1)
                .and_then(|t| t.split('}').next())
                .is_some_and(|b| b.contains("backdrop-filter: blur(")),
            "Obsidian Glass signature backdrop-filter must remain intact on {signature}"
        );
    }
}

#[test]
fn a_live_line_keeps_its_height_from_one_phase_to_the_next() {
    let css = krewos_web::styles::APP_CSS;
    let status = css
        .split(".utterance__tool,\n.utterance__thinking {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("tool and thought share one status line rule");
    assert!(status.contains("min-height:"), "{status}");
    assert!(
        css.contains(".utterance--live::after"),
        "the bead breathes at work"
    );
    assert!(
        css.contains(".utterance--live::before")
            && css.contains(".utterance--live[data-live-phase=\"thinking\"]")
            && css.contains(".utterance--live[data-live-phase=\"tool\"]")
            && css.contains(".utterance--live[data-live-phase=\"speaking\"]"),
        "live line animates its thread segment and differentiates thinking, tool, and speaking phases"
    );
    assert!(
        css.contains("@keyframes mc-tool-scan") && css.contains(".utterance[data-settled]"),
        "tool telemetry capsule scans and finalized live lines settle smoothly"
    );
    assert!(
        !css.contains("· · ·") && css.contains(".utterance__thinking::before"),
        "thinking phase renders a fluid luminous wave instead of literal · · · dots"
    );
    assert!(
        css.contains(".stream .utterance[data-live-agent]"),
        "a live line enters once"
    );
    for gone in ["data-tool-run", "utterance--draft", "utterance--tool"] {
        assert!(!css.contains(gone), "{gone}: one live line per agent");
    }
}

#[test]
fn three_d_orrery_turns_field_into_full_viewport_spatial_stage() {
    let css = krewos_web::styles::APP_CSS;
    assert!(
        css.contains(".cosmos:has(.orrery[data-ready]) > .field")
            && css.contains("position: fixed"),
        "when WebGL is ready, the 3D cosmos spans the full viewport across views"
    );
    assert!(
        css.contains(".field:has(> .orrery[data-ready]) .sigil__svg") && css.contains("opacity: 0"),
        "3D celestial bodies replace the flat 2D SVG spheres in the sky while preserving hitboxes"
    );
    assert!(
        css.contains(".cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star")
            && css
                .contains(".cosmos[data-view=\"circle\"] .field:has(> .orrery[data-ready]) .star")
            && css.contains("--body: var(--star-px, 5.4rem)")
            && css.contains("--body: var(--star-px, 4.5rem)")
            && css.contains("@keyframes mc-conv-lane-in")
            && !css.contains(".cosmos[data-view=\"circle\"] .field .star[data-sun]"),
        "intimate and circle star labels project onto their 3D celestial bodies with live --star-px anchoring and coordinated lane fade-in"
    );
    assert!(
        css.contains(
            ".cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star .sigil__name"
        ) && css.contains(
            ".cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star .sigil__title"
        ) && css.contains(
            ".cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star .star__edit"
        ),
        "intimate 3D HUD cartouche keeps agent name, title, and reshape button visible above stream"
    );
    assert!(
        css.contains(".field .sigil__svg {\n  opacity: 0;")
            && css.contains(".field .sigil__svg * {\n  display: none;\n  animation: none;\n}")
            && css.contains(".cosmos:has(.orrery[data-ready]) .genesis__preview .sigil__svg")
            && css.contains(".field:not(:has(> .orrery[data-ready])) .sigil__art::before")
            && css.contains(".star .inscription::before {\n  display: none;")
            && css.contains(
                ".star .inscription > .inscription__plain {\n  color: inherit;\n  opacity: 1;"
            ),
        "enriched UX never flashes flat 2D sigils on agent stars while WebGL wakes and suspends hidden SVG animations"
    );
}

#[test]
fn cosmos_field_labels_resist_right_edge_truncation_and_keep_high_contrast_over_dust() {
    let css = krewos_web::styles::APP_CSS;
    let star_block = css
        .split("\n.star {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".star block");
    assert!(
        star_block.contains("width: max-content;") && star_block.contains("max-width: 15rem;"),
        ".star must use width: max-content and max-width: 15rem so right-side orbits never shrink-to-fit and truncate titles: {star_block}"
    );
    assert!(
        css.contains("html[data-scripted] .cosmos[data-view=\"field\"] .star[data-orbit]")
            && css.contains(
                ".cosmos[data-view=\"field\"]:has(.orrery[data-ready]) .star[data-orbit]"
            ),
        "scripted / 3D field orbiters must not multiply parent .star opacity with child --label-alpha"
    );
    let shadow_block = css
        .split(".star :is(.sigil__name, .sigil__title),\n.field:has(> .orrery[data-ready]) .star :is(.sigil__name, .sigil__title) {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("star label text-shadow block");
    assert!(
        shadow_block.matches("var(--void)").count() >= 4,
        "star labels must use a dense multi-layer --void text-shadow to carve crisp contrast over the ochre dust disc: {shadow_block}"
    );
    assert!(
        css.contains(".cosmos[data-view=\"field\"] .star .sigil__title {")
            && css.contains("color-mix(in srgb, var(--ink) 74%, var(--glow) 26%)"),
        "field titles must use a cool lunar silver-blue tint to contrast against warm golden dust"
    );
    for selector in [
        ".cosmos[data-view=\"intimate\"] .field .star .sigil__name,\n.cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star .sigil__name {",
        ".cosmos[data-view=\"circle\"] .field .star .sigil__name,\n.cosmos[data-view=\"circle\"] .field:has(> .orrery[data-ready]) .star .sigil__name {",
    ] {
        let block = css
            .split(selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing rule for {selector}"));
        assert!(
            block.contains("font-size: 1rem;")
                && block.contains("font-weight: 600;")
                && block.contains("letter-spacing: 0.02em;")
                && block.contains("color: var(--ink);")
                && block.matches("var(--void)").count() >= 4,
            "{selector} must match Cosmos field .sigil__name typography: {block}"
        );
    }
    for selector in [
        ".cosmos[data-view=\"intimate\"] .field .star .sigil__title,\n.cosmos[data-view=\"intimate\"] .field:has(> .orrery[data-ready]) .star .sigil__title {",
        ".cosmos[data-view=\"circle\"] .field .star .sigil__title,\n.cosmos[data-view=\"circle\"] .field:has(> .orrery[data-ready]) .star .sigil__title {",
    ] {
        let block = css
            .split(selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing rule for {selector}"));
        assert!(
            block.contains("font-size: 0.8rem;")
                && block.contains("font-weight: 450;")
                && block.contains("letter-spacing: 0.015em;")
                && block.contains("color: #c6d4ec;")
                && block.contains("color: color-mix(in srgb, var(--ink) 74%, var(--glow) 26%);")
                && block.matches("var(--void)").count() >= 4,
            "{selector} must match Cosmos field .sigil__title typography: {block}"
        );
    }
    assert!(
        css.contains(".cosmos[data-view=\"field\"] .star[data-orbit][data-rings]")
            && css.contains("--label-ring-gap:"),
        "ringed planets in the field must reserve extra vertical gap below their ring for the label"
    );
}

#[test]
fn tool_panels_use_inset_obsidian_panel_while_observatory_rituals_follow_golden_ratio() {
    let css = krewos_web::styles::APP_CSS;
    for token in [
        "--mc-phi: 1.618034;",
        "--mc-phi-fr: 1.618034fr;",
        "--mc-panel-width: 76.3932vw;",
        "--mc-panel-height: 81.265dvh;",
        "--mc-panel-top: 15.6dvh;",
        "--bg-void: #000000;",
        "--bg-recessed: #030406;",
        "--bg-canvas: #06070a;",
        "--bg-surface: #0a0b0f;",
        "--bg-active: #14161d;",
        "--border-subtle: rgb(255 255 255 / 0.06);",
        "--border-panel: rgb(255 255 255 / 0.07);",
        "--mc-split-gap: 8px;",
        "--mc-split-left:",
        "--mc-split-width:",
        "--mc-split-height:",
    ] {
        assert!(
            css.contains(token),
            "layout or neutral obsidian token must be defined on :root: {token}"
        );
    }

    // Creation & Reshape consoles (New/Reshape Agent, Empty-crew onboarding, New/Reshape Circle)
    // and all 7 tool/inspection consoles render as full-width 8px Inset Panels right of the Meridian.
    for selector in [
        ".genesis__dialog:modal {",
        ".cosmos[data-crew-empty=\"true\"] .genesis__dialog[open]:not(:modal) {",
        ".circle-form:is([open], :target) .circle-form__dialog,\n.circles__row:has([data-circle-rename-form]:not([hidden])) .circle-form__dialog {",
        ".workspace__dialog:modal {",
        ".routines__dialog:modal {",
        ".browser__dialog:modal {",
        ".vault__dialog:modal {",
        ".permissions__dialog:modal {",
        ".terminal__dialog:modal {",
        ".diff__dialog:modal {",
    ] {
        let block = css
            .split(selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing Inset Panel modal rule for {selector}"));
        assert!(
            block.contains("width: var(--mc-split-width)")
                && block.contains("height: var(--mc-split-height)")
                && block.contains("max-width: var(--mc-split-width)")
                && block.contains("max-height: var(--mc-split-height)")
                && block.contains(
                    "margin: var(--mc-split-gap) var(--mc-split-gap) var(--mc-split-gap) var(--mc-split-left)"
                )
                && block.contains("overflow: hidden"),
            "{selector} must render as an 8px Inset Panel right of the Meridian: {block}"
        );
    }

    // 5-step neutral obsidian luminance scale locked across all tool consoles.
    for token_decl in [
        "--bg-void: #000000;",
        "--bg-recessed: #030406;",
        "--bg-canvas: #06070a;",
        "--bg-surface: #0a0b0f;",
        "--bg-active: #14161d;",
    ] {
        assert!(
            css.contains(token_decl),
            "00_tokens.css must define the 5-step obsidian luminance scale token: {token_decl}"
        );
    }

    // Inset Panel uses unified --bg-canvas base, 12px radius, subtle 7% white border, no cyan top filament, and no Expand/Restore controls.
    assert!(
        !css.contains(".console-fs-btn") && !css.contains("-fullscreen=\"true\""),
        "Inset Panel consoles must omit obsolete Expand/Restore fullscreen controls and CSS"
    );
    assert!(
        css.contains("border-radius: 12px;")
            && css.contains("border: 1px solid var(--border-panel);")
            && css.contains("background: var(--bg-canvas);")
            && css.contains("box-shadow: none;"),
        "Inset Panel consoles must use 12px radius, subtle neutral 1px panel border, unified --bg-canvas base, and no floating shadow"
    );
    assert!(
        css.contains(".terminal__dialog:modal")
            && css.contains(".diff__dialog:modal")
            && css.contains("> .field > .orrery[data-ready]"),
        "opening any Inset Panel tool console must dim the 3D planet into pure --bg-void (#000000)"
    );

    // Active agent pills across consoles match the monochrome Meridian station aesthetic using --bg-active (only the 6px dot carries hue).
    for chosen_selector in [
        ".workspace__agent-pill[data-chosen] {",
        ".routines__filter-pill[data-chosen] {",
        ".browser__agent-pill[data-chosen] {",
    ] {
        let block = css
            .split(chosen_selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing active pill rule for {chosen_selector}"));
        assert!(
            block.contains("background: var(--bg-active);")
                && block.contains("border-color: rgb(255 255 255 / 0.14);")
                && !block.contains("--sigil-hue"),
            "{chosen_selector} must use --bg-active without cyan/hue glow: {block}"
        );
    }

    let empty_crew_dialog = css
        .split(".cosmos[data-crew-empty=\"true\"] .genesis__dialog[open]:not(:modal) {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("empty crew genesis dialog rule");
    assert!(
        empty_crew_dialog.contains("position: fixed") && empty_crew_dialog.contains("inset: 0"),
        "Helios creation dialog on empty crew must be fixed directly on the viewport (bypassing <details> height collapse) with the exact same positioning as Genesis/Reshape modals: {empty_crew_dialog}"
    );
    assert!(
        css.contains(".genesis__close[hidden]") && css.contains("display: none"),
        "hidden close button on empty-crew Helios creation must stay display:none despite .genesis__close {{ display: grid }}"
    );

    for stale_cap in ["min(54rem", "min(68rem", "min(70rem", "min(78rem"] {
        assert!(
            !css.contains(stale_cap),
            "tool panels must scale proportionally without fixed rem width caps: {stale_cap}"
        );
    }

    for panes_selector in [
        ".genesis__columns {",
        ".workspace__panes {",
        ".routines__panes {",
    ] {
        let block = css
            .split(panes_selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing panes rule for {panes_selector}"));
        assert!(
            block.contains("flex: 1 1 0%")
                && block.contains("min-height: 0")
                && block
                    .contains("grid-template-columns: minmax(0, 1fr) minmax(0, var(--mc-phi-fr))"),
            "{panes_selector} must fill the golden panel height and split columns in the golden ratio (1 : φ): {block}"
        );
    }
}

#[test]
fn panels_use_airy_borderless_glass_horizon_inputs_and_meridian_pills() {
    let css = krewos_web::styles::APP_CSS;

    // 1. Outer console envelope: unified neutral obsidian Inset Panel card (12px radius, 1px subtle border).
    let console_block = css
        .split(".genesis__console {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".genesis__console block");
    assert!(
        console_block.contains("padding: 0;")
            && console_block.contains("border-radius: 12px;")
            && console_block.contains("border: 1px solid var(--border-panel);")
            && console_block.contains("box-shadow: none;")
            && !console_block.contains("backdrop-filter:")
            && !console_block.contains("radial-gradient("),
        "outer console must use the unified neutral obsidian Inset Panel shell: {console_block}"
    );
    let header_block = css
        .split(".genesis__header {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".genesis__header block");
    assert!(
        header_block.contains("height: 2.75rem;")
            && header_block.contains("background: var(--bg-surface);")
            && header_block.contains("border-bottom: 1px solid var(--border-subtle);"),
        ".genesis__header must match the unified 2.75rem --bg-surface chrome bar: {header_block}"
    );
    let footer_block = css
        .split(".genesis__footer {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".genesis__footer block");
    assert!(
        footer_block.contains("background: var(--bg-surface);")
            && footer_block.contains("border-top: 1px solid rgb(255 255 255 / 0.1);")
            && footer_block.contains("justify-content: space-between;"),
        ".genesis__footer must anchor cleanly at the bottom on --bg-surface with a crisp top hairline and balanced left/right alignment: {footer_block}"
    );
    assert!(
        css.contains(".genesis__dial {\n")
            && css.contains(".genesis__field :is(input, textarea) {"),
        "console defines dials and recessed obsidian inputs"
    );

    // 2. No nested 'Russian doll' boxes inside controls; all 2-column consoles follow the
    // monotonic left -> right obsidian luminance gradient (`--bg-void` -> `--bg-canvas` -> `--bg-surface`).
    for nested_selector in [".genesis__morphology {", ".genesis__dial {"] {
        let block = css
            .split(nested_selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing rule for {nested_selector}"));
        assert!(
            block.contains("border: 0;") && block.contains("background: transparent;"),
            "{nested_selector} must not wrap content in a nested bordered box: {block}"
        );
    }

    // Monotonic left -> right luminance gradient across all 2-column views (Terminal, Explorer,
    // Routines, Vault, New/Reshape Agent, New/Reshape Circle):
    // Meridian (--bg-void #000000) -> left pane (--bg-canvas #06070a) -> right pane (--bg-surface #0a0b0f),
    // with recessed wells (--bg-recessed #030406) inside the elevated surfaces.
    for (selector, expected_bg, expected_divider) in [
        (
            ".genesis__identity {",
            "background: var(--bg-canvas);",
            "border-right: 1px solid var(--border-subtle);",
        ),
        (
            ".genesis__forge > .genesis__pane-body {",
            "background: var(--bg-surface);",
            "",
        ),
        (
            ".circle-form__identity > .genesis__pane-body {",
            "background: var(--bg-canvas);",
            "",
        ),
        (
            ".circle-form__roster {",
            "background: var(--bg-surface);",
            "",
        ),
        (
            ".terminal__stage {",
            "background: var(--bg-canvas);",
            "border: 0;",
        ),
        (
            ".terminal__drawer {",
            "background: var(--bg-surface);",
            "border-left: 1px solid var(--border-subtle);",
        ),
        (
            ".workspace__bar {",
            "background: var(--bg-canvas);",
            "border-bottom: 1px solid var(--border-subtle);",
        ),
        (
            ".workspace__browser {",
            "background: var(--bg-canvas);",
            "border-right: 1px solid var(--border-subtle);",
        ),
        (
            "\n\n.workspace__preview {",
            "background: var(--bg-surface);",
            "",
        ),
        (
            "\n\n.routines__list-pane {",
            "background: var(--bg-canvas);",
            "border-right: 1px solid var(--border-subtle);",
        ),
        (
            "\n\n.routines__detail-pane {",
            "background: var(--bg-surface);",
            "",
        ),
    ] {
        let block = css
            .split(selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing two-tone rule for {selector}"));
        assert!(
            block.contains(expected_bg)
                && (expected_divider.is_empty() || block.contains(expected_divider)),
            "{selector} must apply the unified 5-token luminance hierarchy ({expected_bg} / {expected_divider}): {block}"
        );
    }

    // 3. Recessed obsidian inputs on Agent & Circle creation/edit consoles (matching Vault);
    // base Routines inputs preserve their horizon underline.
    for recessed_input in [
        ".genesis__field :is(input, textarea) {",
        ".circles__rename-form .circles__rename-input {",
    ] {
        let block = css
            .split(recessed_input)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing recessed input rule for {recessed_input}"));
        assert!(
            block.contains("background: var(--bg-recessed);")
                && block.contains("border: 1px solid var(--border-subtle);")
                && block.contains("border-radius: 8px;"),
            "{recessed_input} must use recessed obsidian well styling matching Vault: {block}"
        );
    }
    let routines_input = css
        .split(".routines__input,\n.routines__select,\n.routines__textarea {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("missing base routines input rule");
    assert!(
        routines_input.contains("border: 0;")
            && routines_input.contains("border-bottom: 1px solid"),
        "base .routines__input/.routines__select/.routines__textarea keeps bottom horizon line: {routines_input}"
    );

    // 4. Meridian-style pills and secondary actions: borderless & transparent at rest.
    for pill_selector in [
        ".genesis__pill {",
        ".workspace__agent-pill {",
        ".workspace__action {",
        ".routines__filter-pill,\n.routines__preset-pill {",
        ".routines__action {",
        ".browser__agent-pill {",
        ".browser__action {",
        ".terminal__action {",
        ".terminal__tab-group {",
        ".genesis__close {",
    ] {
        let block = css
            .split(pill_selector)
            .nth(1)
            .and_then(|tail| tail.split('}').next())
            .unwrap_or_else(|| panic!("missing pill rule for {pill_selector}"));
        assert!(
            block.contains("border: 1px solid transparent;")
                && block.contains("background: transparent;"),
            "{pill_selector} must be borderless and transparent at rest like Meridian stations: {block}"
        );
    }
}

#[test]
fn clickable_console_tool_pills_have_pointer_cursor_and_hover_feedback() {
    use krewos_web::{
        agents_model::AgentListItem,
        bootstrap::{CosmosView, LiveTurnView, ShellBootstrap},
        cosmos::cosmos_html,
        persona::Persona,
        shell_progressive::SHELL_JS_MODULES,
        styles::APP_CSS,
    };

    let id = "jamie".to_string();
    let mut bootstrap = ShellBootstrap {
        view: CosmosView::Intimate(id.clone()),
        agents: vec![AgentListItem {
            id: id.clone(),
            name: "Jamie".into(),
            title: "Engineer".into(),
            description: "Platform engineer".into(),
            persona: Persona::derived_from_seed(&id),
        }],
        ..Default::default()
    };

    for (tool_name, expected_console) in [
        ("shell_exec", Some("terminal")),
        ("terminal", Some("terminal")),
        ("browser_navigate", Some("browser")),
        ("routine_list", Some("routines")),
        ("request_secret", Some("vault")),
        ("send_to_agent", None),
    ] {
        bootstrap.live = vec![LiveTurnView {
            agent_id: id.clone(),
            tool_name: Some(tool_name.to_string()),
            draft: None,
        }];
        let html = cosmos_html(&bootstrap);
        match expected_console {
            Some(console) => assert!(
                html.contains(&format!(
                    r#"data-tool-console="{console}" class="utterance__tool-name">{tool_name}</code>"#
                )),
                "expected `{tool_name}` pill to carry data-tool-console=\"{console}\", got: {html}"
            ),
            None => assert!(
                !html.contains("data-tool-console"),
                "non-console tool `{tool_name}` must not carry data-tool-console, got: {html}"
            ),
        }
    }

    let pointer_rule = APP_CSS
        .split(".utterance__tool-name[data-tool-console] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("missing .utterance__tool-name[data-tool-console] CSS rule");
    assert!(
        pointer_rule.contains("cursor: pointer;"),
        "clickable tool pills must use cursor: pointer, got: {pointer_rule}"
    );
    assert!(
        APP_CSS.contains(".utterance__tool-name[data-tool-console]:hover {"),
        "clickable tool pills must define a hover visual feedback rule"
    );

    for (module_name, expected_console) in [
        ("93_browser.js", "browser"),
        ("94_routines.js", "routines"),
        ("95_vault.js", "vault"),
        ("96_terminal.js", "terminal"),
    ] {
        let src = SHELL_JS_MODULES
            .iter()
            .find(|(name, _)| *name == module_name)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| panic!("missing JS module {module_name}"));
        assert!(
            src.contains("target.closest(\".utterance--live .utterance__tool-name\")")
                && src.contains(&format!("data-tool-console\") === \"{expected_console}\"")),
            "{module_name} must wire clicks on `.utterance--live .utterance__tool-name` for `{expected_console}`"
        );
    }
}
