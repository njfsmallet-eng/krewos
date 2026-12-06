use krewos_web::agents_model::AgentListItem;
use krewos_web::bootstrap::{CosmosView, ShellBootstrap};
use krewos_web::browser::{BrowserConsoleModel, UI_BROWSER_PATH, browser_console_html};
use krewos_web::cosmos::cosmos_html;
use krewos_web::meridian::BROWSER_PATH;
use krewos_web::persona::Persona;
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
        ..Default::default()
    }
}

#[test]
fn cosmos_renders_browser_meridian_station_and_modal_dialog() {
    let bootstrap = sample_bootstrap(CosmosView::Intimate("nyx".to_string()));
    let html = cosmos_html(&bootstrap);

    assert!(
        html.contains("data-circles-browser"),
        "Meridian must include the Browser station button"
    );
    assert!(
        html.contains("data-browser-dialog") && !html.contains("data-browser-fullscreen"),
        "main.cosmos must include the Frameless Split Browser dialog without obsolete fullscreen attribute"
    );
    assert!(
        !html.contains("<span class=\"genesis__eyebrow\">Browser</span>")
            && !html.contains("Browser ·"),
        "Browser console header must omit the redundant uppercase 'Browser' eyebrow so agent pills align with Terminal"
    );
    assert!(
        html.contains(&format!("data-browser-ui-path=\"{UI_BROWSER_PATH}\"")),
        "dialog must point to the /ui/browser fragment route"
    );
    assert!(
        html.contains("data-browser-console") && html.contains("data-browser-agent=\"nyx\""),
        "intimate view must pre-select the active agent in the Browser console"
    );
    assert!(
        html.contains("data-browser-frame")
            && html.contains(&format!("data-browser-src=\"{BROWSER_PATH}\""))
            && html.contains("src=\"about:blank\"")
            && html.contains("allow=\"clipboard-read; clipboard-write\""),
        "browser iframe must lazy-load /browser/ on open and grant clipboard-read/clipboard-write permissions"
    );
    let header_rule = APP_CSS
        .split(".browser__header {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".browser__header rule");
    assert!(
        header_rule.contains("flex-wrap: nowrap;")
            && header_rule.contains("height: 2.75rem;")
            && header_rule.contains("padding: 0 0.75rem 0 0.85rem;")
            && header_rule.contains("border-bottom: 1px solid var(--border-subtle);"),
        "Browser header must match Terminal's 2.75rem single-bar geometry so agent pills stay pixel-locked across tools: {header_rule}"
    );
    assert!(
        APP_CSS.contains(
            ".browser__close {\n  display: none;\n  flex: 0 0 auto;\n  align-self: center;"
        ) && APP_CSS
            .contains("@media (max-width: 720px) {\n  .browser__close {\n    display: grid;"),
        "Browser close button (×) must stay hidden on desktop (Meridian + Ctrl+J toggle) and appear on narrow viewports"
    );
    let console_rule = APP_CSS
        .split(".browser__console {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect(".browser__console rule");
    assert!(
        console_rule.contains("padding: 0;") && console_rule.contains("gap: 0;"),
        "browser console must remove outer padding and gap so the viewport fills edge-to-edge: {console_rule}"
    );
    assert!(
        !APP_CSS.contains("data-browser-fullscreen") && APP_CSS.contains(".browser__dialog:modal"),
        "browser dialog must use Frameless Split sizing without fullscreen override"
    );
}

#[test]
fn browser_console_renders_streamlined_header_and_offline_fallback() {
    let bootstrap = sample_bootstrap(CosmosView::Field);
    let connected_model = BrowserConsoleModel {
        selected_agent_id: "helios".to_string(),
        connected: true,
        tab_index: Some(0),
        tab_title: "KrewOS Docs".to_string(),
        tab_url: "https://example.com/docs".to_string(),
        tab_crashed: false,
        notice: None,
    };

    let html_connected = browser_console_html(&bootstrap, &connected_model);
    assert!(
        html_connected.contains("data-browser-connected=\"true\""),
        "connected console must expose connected state"
    );
    assert!(
        !html_connected.contains("<span class=\"genesis__eyebrow\">Browser</span>")
            && !html_connected.contains("Browser ·"),
        "Browser console must omit the redundant 'Browser' eyebrow so agent pills start flush left"
    );
    assert!(
        !html_connected.contains("data-browser-fullscreen-toggle")
            && !html_connected.contains("console-fs-btn")
            && !html_connected.contains("⤢ Expand")
            && !html_connected.contains("⤡ Restore")
            && html_connected.contains("data-browser-reset-ask")
            && html_connected.contains("data-browser-reset-confirm")
            && html_connected.contains("data-browser-reset-keep")
            && html_connected.contains("data-browser-reset-yes")
            && html_connected
                .contains("data-browser-reset-path=\"/api/agents/helios/browser/reset\"")
            && !html_connected.contains("data-browser-popout")
            && !html_connected.contains("data-browser-refresh")
            && !html_connected.contains("browser__bar"),
        "streamlined Frameless Split header must include Reset profile confirmation and Close without Expand, Pop-out, or secondary bar"
    );

    let offline_model = BrowserConsoleModel {
        selected_agent_id: "helios".to_string(),
        connected: false,
        tab_index: None,
        tab_title: String::new(),
        tab_url: String::new(),
        tab_crashed: false,
        notice: Some("Browser sidecar is offline.".to_string()),
    };

    let html_offline = browser_console_html(&bootstrap, &offline_model);
    assert!(
        html_offline.contains("data-browser-connected=\"false\""),
        "offline console must record disconnected state"
    );
    assert!(
        html_offline.contains("Browser sidecar is offline."),
        "notice must be rendered when provided"
    );
    assert!(
        html_offline.contains("data-browser-offline"),
        "offline placeholder must be rendered inside the console"
    );
}

#[test]
fn browser_transitions_keep_panel_opaque_preserve_live_iframe_and_bridge_clipboard() {
    let pending_rule = APP_CSS
        .split(".browser__console[data-pending] {")
        .nth(1)
        .and_then(|tail| tail.split('}').next())
        .expect("browser pending rule");
    assert!(
        !pending_rule.contains("opacity:"),
        "browser pending state must never lower panel opacity: {pending_rule}"
    );

    let br_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "93_browser.js")
        .map(|(_, src)| *src)
        .expect("93_browser.js module");
    assert!(
        !br_js.contains("consoleEl.replaceWith(next)")
            && br_js.contains("copyAttributes(next, consoleEl)")
            && br_js.contains("replaceChildren(")
            && !br_js.contains("data-browser-fullscreen-toggle")
            && br_js.contains("syncOrbitPause")
            && br_js.contains("switchCosmosToAgent(preferredAgent)")
            && br_js.contains("switchCosmosToAgent(nextAgent)"),
        "93_browser.js must patch in place, omit obsolete fullscreen toggle, sync orbit pause, and switch the background Cosmos view on modal open and agent click"
    );
    let const_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "60_constellation.js")
        .map(|(_, src)| *src)
        .expect("60_constellation.js module");
    assert!(
        const_js.contains("function switchCosmosToAgent(")
            && const_js.contains("[data-browser-dialog][open]")
            && const_js.contains("[data-workspace-dialog][open]"),
        "60_constellation.js must expose switchCosmosToAgent and preserve open Browser/Workspace/Terminal dialogs across morphCosmos"
    );
    assert!(
        br_js.contains("krewos:browser-clipboard")
            && br_js.contains("navigator.clipboard")
            && !br_js.contains("readText"),
        "93_browser.js must bridge clipboard sync via paste events and writeText without calling readText (which triggers Safari 'Coller' popups)"
    );

    let dockerfile = include_str!("../../../../Dockerfile");
    assert!(
        dockerfile.contains("gcr.io/distroless/cc-debian13")
            && dockerfile.contains("xserver-xorg-core")
            && dockerfile.contains("xserver-xorg-video-dummy")
            && !dockerfile.contains("libkrewos_x264.so")
            && !dockerfile.contains("libx264-dev")
            && !dockerfile.contains("tigervnc-standalone-server")
            && !dockerfile.contains("novnc")
            && dockerfile.contains("GTK_THEME=Adwaita:dark")
            && dockerfile.contains("fonts-noto-core")
            && dockerfile.contains("fonts-dejavu-core")
            && dockerfile.contains("/etc/fonts/local.conf")
            && dockerfile.contains("sed -i 's/\\r$//'"),
        "Distroless Dockerfile must replace TigerVNC/noVNC with rootless Xorg dummy (pure-Rust lossless, no libx264) while keeping fontconfig antialiasing, dark GTK theme, and CRLF stripping"
    );

    let agent_pool = include_str!("../../../../deploy/browser/krewosAgentPool.js");
    assert!(
        agent_pool.contains("XMoveResizeWindow")
            && agent_pool.contains("XDisplayWidth")
            && agent_pool.contains("XDisplayHeight")
            && agent_pool.contains("/usr/lib/x86_64-linux-gnu/libX11.so.6")
            && agent_pool.contains("/usr/lib/aarch64-linux-gnu/libX11.so.6")
            && !agent_pool.contains("\"--window-size=1920,1080\"")
            && agent_pool.contains("--disable-gpu-rasterization")
            && agent_pool.contains("--font-render-hinting=medium")
            && agent_pool.contains("--remote-debugging-pipe")
            && !agent_pool.contains("--remote-debugging-port")
            && agent_pool.contains("--force-dark-mode")
            && agent_pool.contains("--enable-features=WebUIDarkMode,WebContentsForceDark")
            && agent_pool.contains("--blink-settings=forceDarkModeEnabled=true")
            && agent_pool.contains("color_scheme: 2")
            && agent_pool.contains("color_scheme2: 2")
            && agent_pool.contains("is_grayscale: true")
            && agent_pool.contains("prefs.browser.custom_chrome_frame = false;")
            && agent_pool.contains("ROOT_BG_PIXEL = 0x111114n")
            && agent_pool.contains("--load-extension=")
            && agent_pool.contains("obsidian-theme")
            && agent_pool.contains("dismissStartupThemeInfobar")
            && agent_pool.contains("mode: 0o2770")
            && agent_pool.contains("fs.chmodSync(downloadDir, 0o2770)"),
        "krewosAgentPool.js must use --remote-debugging-pipe (no TCP CDP port), --disable-gpu-rasterization, multiarch X11 FFI, dynamic X11 window sizing, dark mode flags, obsidian Chromium theme extension (--load-extension) with startup theme-infobar dismissal, --bg-canvas root bg (0x111114), disabled Chromium CSD window buttons (custom_chrome_frame = false), and 0o2770 group-shared downloadDir permissions"
    );

    let spawn_body = agent_pool
        .split("async function spawnAgentEntry(")
        .nth(1)
        .and_then(|tail| tail.split("\nasync function resolveCall(").next())
        .expect("spawnAgentEntry body");
    let dismiss_pos = spawn_body
        .find("await dismissStartupThemeInfobar(browserContext);")
        .expect("spawnAgentEntry must invoke dismissStartupThemeInfobar(browserContext)");
    let ctx_pos = spawn_body
        .find("const context = new pwDeps.Context(browserContext,")
        .expect("spawnAgentEntry must construct pwDeps.Context");
    let sync_pos = spawn_body
        .find("syncX11Stacking();")
        .expect("spawnAgentEntry must invoke syncX11Stacking()");
    assert!(
        dismiss_pos < ctx_pos && ctx_pos < sync_pos,
        "dismissStartupThemeInfobar must replace the startup about:blank tab before Playwright Context attaches and before raising the X11 window"
    );

    let theme_manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/browser/obsidian-theme/manifest.json");
    let theme_manifest = std::fs::read_to_string(&theme_manifest_path)
        .expect("deploy/browser/obsidian-theme/manifest.json must exist");
    assert!(
        theme_manifest.contains("\"manifest_version\": 3")
            && theme_manifest.contains("\"frame\": [17, 17, 20]")
            && theme_manifest.contains("\"toolbar\": [26, 26, 30]")
            && theme_manifest.contains("\"omnibox_background\": [9, 9, 11]"),
        "Chromium obsidian theme manifest must bind frame/toolbar/omnibox to KrewOS --bg-canvas/--bg-surface/--bg-recessed tokens: {theme_manifest}"
    );

    let patch_mcp = include_str!("../../../../deploy/browser/patch-playwright-mcp.js");
    assert!(
        patch_mcp.contains("PipeTransport2")
            && patch_mcp.contains(
                "this._connectOverCDPImpl(progress2, chromeTransport, closeAndWait, options, onClose)"
            )
            && patch_mcp.contains("x-krewos-mcp-token"),
        "patch-playwright-mcp.js must wire PipeTransport2 with closeAndWait for pipe:// CDP and x-krewos-mcp-token authentication"
    );

    let supervisor = include_str!("../../../runtime/src/container_supervisor.rs");
    let viewer_html = include_str!("../../../runtime/src/browser_stream/client_html.rs");
    assert!(
        supervisor.contains("/usr/lib/xorg/Xorg")
            && supervisor.contains("--browser-stream")
            && supervisor.contains("XORG_DUMMY_CONF")
            && supervisor.contains("BROWSER_STREAM_INDEX_HTML")
            && supervisor.contains("GTK_SETTINGS_INI")
            && supervisor.contains("gtk-decoration-layout=:")
            && supervisor.contains("custom_chrome_frame")
            && viewer_html.contains("createImageBitmap")
            && viewer_html.contains("FRAME_OP_COPY_RECT")
            && !viewer_html.contains("VideoDecoder")
            && viewer_html.contains("/browser/stream")
            && viewer_html.contains("krewos:browser-clipboard")
            && viewer_html.contains("krewos:host-clipboard")
            && !viewer_html.contains("readText")
            && viewer_html.contains("krewos:toggle-panel")
            && viewer_html.contains("#111114"),
        "container_supervisor.rs must supervise rootless Xorg dummy + krewos --browser-stream, suppress Chromium/GTK window buttons, and serve the 100% lossless Obsidian viewer with CopyRect, clipboard sync, and Ctrl+J / Ctrl+` forwarding"
    );

    let dockerfile = include_str!("../../../../Dockerfile");
    assert!(
        dockerfile
            .contains("COPY deploy/browser/obsidian-theme /opt/playwright-mcp/obsidian-theme"),
        "Dockerfile must bundle the Chromium obsidian theme"
    );

    let browser_js = SHELL_JS_MODULES
        .iter()
        .find(|(name, _)| *name == "93_browser.js")
        .map(|(_, src)| *src)
        .expect("93_browser.js");
    assert!(
        browser_js.contains("krewos:toggle-panel")
            && browser_js.contains("rememberMeridianToolPanel"),
        "93_browser.js must remember Browser as the active Meridian panel and handle krewos:toggle-panel messages from the noVNC iframe"
    );
}

#[test]
fn release_pipeline_and_dockerfile_avoid_multiarch_enospc() {
    let dockerfile = include_str!("../../../../Dockerfile");
    assert!(
        !dockerfile.contains("cp -a /etc /usr /var")
            && dockerfile
                .contains("install -d -m 1775 -o root -g browser /workspace-stage/workspace")
            && dockerfile.contains(
                "install -d -m 0775 -o browser -g browser /workspace-stage/workspace/downloads"
            )
            && dockerfile.contains("COPY --from=rootfs-builder /etc /etc")
            && dockerfile.contains("COPY --from=rootfs-builder /usr /usr")
            && dockerfile.contains("COPY --from=rootfs-builder /var /var")
            && dockerfile.contains("COPY --from=rootfs-builder /app /app")
            && dockerfile.contains("COPY --from=rootfs-builder /workspace-stage/ /"),
        "Dockerfile must copy sculpted directories directly into Distroless without duplicating ~1.2 GB per arch via cp -a into /rootfs"
    );

    let rootfs_stage = dockerfile
        .split("AS rootfs-builder")
        .nth(1)
        .and_then(|rest| rest.split("AS runtime").next())
        .unwrap_or("");
    let apt_run_pos = rootfs_stage.find("apt-get install").unwrap_or(usize::MAX);
    let purge_pos = rootfs_stage.find("dpkg --purge --force-all").unwrap_or(0);
    let between_apt_and_purge = if apt_run_pos < purge_pos {
        &rootfs_stage[apt_run_pos..purge_pos]
    } else {
        "RUN "
    };
    assert!(
        apt_run_pos < purge_pos
            && !between_apt_and_purge.contains("\nRUN ")
            && !between_apt_and_purge.contains("\nCOPY "),
        "rootfs-builder must purge build/python/apt packages inside the same RUN layer as apt-get install so multi-arch BuildKit layers do not bloat GHA disk"
    );

    let release_yml = include_str!("../../../../.github/workflows/release.yml");
    let free_disk_pos = release_yml
        .find("/usr/local/lib/android")
        .unwrap_or(usize::MAX);
    let build_push_pos = release_yml
        .find("Build and push private krewos runtime image")
        .unwrap_or(0);
    assert!(
        free_disk_pos < build_push_pos
            && release_yml.contains("/usr/share/dotnet")
            && release_yml.contains("/opt/ghc")
            && release_yml.contains("/opt/hostedtoolcache/CodeQL"),
        "release.yml must reclaim unused GitHub runner SDK disk space before multi-arch Buildx"
    );
    assert!(
        !release_yml.contains("docker/setup-qemu-action"),
        "release.yml must build arm64 natively without QEMU emulation"
    );
    for required in [
        "ubuntu-latest",
        "linux/amd64",
        "ubuntu-24.04-arm",
        "linux/arm64",
        "push-by-digest=true",
        "scope=krewos-runtime-${{ matrix.arch }}",
        "docker buildx imagetools create",
    ] {
        assert!(
            release_yml.contains(required),
            "release.yml must use native parallel builds + manifest merge (missing '{required}')"
        );
    }
}
