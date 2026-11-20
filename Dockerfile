# syntax=docker/dockerfile:1.7
#
# KrewOS single-container Distroless/Hardened runtime image (`gcr.io/distroless/cc-debian13`):
# - `krewos` Rust binary (Axum + SSR Leptos + 3D Orrery + RFC 6455 VNC WebSocket bridge + supervisor)
# - Unprivileged `nginx` (10004:10004) terminating TLS on :8443 (and HTTP :8080 -> HTTPS + /ca.crt)
# - Unprivileged `browser` (10002:10002) running Xtigervnc (:99, Unix socket), Openbox, and @playwright/mcp (:8931)
# - Per-agent `shell_exec` sandboxes (20001+), MCP stdio sandbox (10001), and Linuxbrew (10003)
# Hardening flags live in compose.yaml.

ARG RUST_IMAGE=docker.io/library/rust:1.99-slim-trixie
ARG DEBIAN_IMAGE=docker.io/library/debian:trixie-slim
ARG DISTROLESS_IMAGE=gcr.io/distroless/cc-debian13
ARG UV_IMAGE=ghcr.io/astral-sh/uv:0.12.23
ARG BUN_IMAGE=docker.io/oven/bun:1.4.2-debian

FROM ${UV_IMAGE} AS uv
FROM ${BUN_IMAGE} AS bun

# -----------------------------------------------------------------------------
# Stage 1: rust-builder — compile the static/stripped `krewos` Rust binary
# -----------------------------------------------------------------------------
# Runs on the build host's native architecture and cross-compiles for $TARGETARCH, so
# multi-arch builds never compile Rust under QEMU emulation.
FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS rust-builder
ARG BUILDARCH
ARG TARGETARCH
WORKDIR /build
# rust-toolchain.toml is not copied: the image toolchain builds the workspace as-is
# (otherwise rustup would download `stable` again inside the build).
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Symbols are stripped by cargo itself: the host `strip` cannot process foreign-arch binaries.
ENV CARGO_PROFILE_RELEASE_STRIP=symbols \
    RUSTFLAGS="--remap-path-prefix=/build=krewos --remap-path-prefix=/usr/local/cargo/registry/src=deps"
RUN set -eu; \
    case "${TARGETARCH}" in \
      amd64) RUST_TARGET=x86_64-unknown-linux-gnu; GCC_PKG=gcc-x86-64-linux-gnu; LIBC_PKG=libc6-dev-amd64-cross; LINKER=x86_64-linux-gnu-gcc ;; \
      arm64) RUST_TARGET=aarch64-unknown-linux-gnu; GCC_PKG=gcc-aarch64-linux-gnu; LIBC_PKG=libc6-dev-arm64-cross; LINKER=aarch64-linux-gnu-gcc ;; \
      *) echo "unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    echo "${RUST_TARGET}" > /rust-target; \
    if [ "${BUILDARCH}" != "${TARGETARCH}" ]; then \
      apt-get update \
      && apt-get install -y --no-install-recommends "${GCC_PKG}" "${LIBC_PKG}" \
      && rm -rf /var/lib/apt/lists/*; \
      rustup target add "${RUST_TARGET}"; \
      printf '[target.%s]\nlinker = "%s"\n' "${RUST_TARGET}" "${LINKER}" >> /usr/local/cargo/config.toml; \
    fi
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target,id=krewos-target-${TARGETARCH} \
    RUST_TARGET="$(cat /rust-target)" \
    && cargo build --release --locked -p krewos-runtime --target "${RUST_TARGET}" \
    && install -m 0755 "target/${RUST_TARGET}/release/krewos" /usr/local/bin/krewos

# -----------------------------------------------------------------------------
# Stage 1b: rust-toolchain — assemble target-arch Rust SDK (`stable` + `wasm32` + `cargo-binstall`)
# -----------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS rust-toolchain
ARG TARGETARCH
ARG CARGO_BINSTALL_VERSION=1.27.0
ARG CARGO_BINSTALL_SHA256_AMD64=b2e4b70fcddc5bd6fd90c5cf8dc17b4cf0ea54a3db16c65ee0307f42c9bd3187
ARG CARGO_BINSTALL_SHA256_ARM64=84f2afefd325e52c92702a1f2a396902301ccdafd7614270cbbf46b9cff3accf
RUN set -eu; \
    case "${TARGETARCH}" in \
      amd64) BINSTALL_ARCH=x86_64; BINSTALL_SHA256="${CARGO_BINSTALL_SHA256_AMD64}" ;; \
      arm64) BINSTALL_ARCH=aarch64; BINSTALL_SHA256="${CARGO_BINSTALL_SHA256_ARM64}" ;; \
      *) echo "unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add clippy rustfmt rust-analyzer rust-src \
    && rustup target add wasm32-unknown-unknown \
    && TC_DIR="$(echo /usr/local/rustup/toolchains/*)" \
    && install -d -m 0755 /rust-sdk/usr/local \
    && cp -a "${TC_DIR}/bin" "${TC_DIR}/lib" "${TC_DIR}/libexec" /rust-sdk/usr/local/ \
    && install -m 0755 /usr/local/cargo/bin/rustup /rust-sdk/usr/local/bin/rustup \
    && BINSTALL_TGZ="/tmp/cargo-binstall.tgz" \
    && curl -fsSL "https://github.com/cargo-bins/cargo-binstall/releases/download/v${CARGO_BINSTALL_VERSION}/cargo-binstall-${BINSTALL_ARCH}-unknown-linux-musl.tgz" -o "${BINSTALL_TGZ}" \
    && echo "${BINSTALL_SHA256}  ${BINSTALL_TGZ}" | sha256sum -c - \
    && tar -xzf "${BINSTALL_TGZ}" -C /rust-sdk/usr/local/bin cargo-binstall \
    && rm -f "${BINSTALL_TGZ}" \
    && chown -R 0:0 /rust-sdk/usr/local \
    && chmod -R u+rwX,go+rX,go-w /rust-sdk/usr/local \
    && find /rust-sdk/usr/local -type f -perm /6000 -exec chmod a-s {} +

# -----------------------------------------------------------------------------
# Stage 2: brew-builder — initialize Homebrew owned by `linuxbrew` (10003:10003)
# -----------------------------------------------------------------------------
FROM ${DEBIAN_IMAGE} AS brew-builder
ARG BREW_UID=10003
ARG BREW_GID=10003
ARG HOMEBREW_REF=main
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash ca-certificates curl file git procps \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid "${BREW_GID}" linuxbrew \
    && useradd --uid "${BREW_UID}" --gid "${BREW_GID}" --home-dir /home/linuxbrew \
        --no-create-home --shell /bin/bash linuxbrew \
    && install -d -m 0755 -o linuxbrew -g linuxbrew \
        /home/linuxbrew /home/linuxbrew/.linuxbrew /home/linuxbrew/.cache

USER linuxbrew
ENV HOMEBREW_NO_ANALYTICS=1 \
    HOMEBREW_NO_ENV_HINTS=1 \
    HOME=/home/linuxbrew
RUN git clone --depth=1 --branch "${HOMEBREW_REF}" https://github.com/Homebrew/brew /home/linuxbrew/.linuxbrew/Homebrew \
    && mkdir -p /home/linuxbrew/.linuxbrew/bin /home/linuxbrew/.linuxbrew/Cellar /home/linuxbrew/.cache \
    && ln -sf ../Homebrew/bin/brew /home/linuxbrew/.linuxbrew/bin/.brew-real \
    && printf '#!/bin/sh\nif [ "$(id -u)" = "%s" ] || [ "$(id -u)" = "0" ]; then\n  HOME=/home/linuxbrew HOMEBREW_CACHE=/home/linuxbrew/.cache XDG_CACHE_HOME=/home/linuxbrew/.cache exec /home/linuxbrew/.linuxbrew/bin/.brew-real "$@"\nfi\nexec /usr/local/bin/krewos --brew-proxy -- "$@"\n' "${BREW_UID}" > /home/linuxbrew/.linuxbrew/bin/brew \
    && chmod 0755 /home/linuxbrew/.linuxbrew/bin/brew \
    && /home/linuxbrew/.linuxbrew/bin/.brew-real config >/dev/null \
    && /home/linuxbrew/.linuxbrew/bin/.brew-real --version \
    && rm -rf /home/linuxbrew/.cache/*

# -----------------------------------------------------------------------------
# Stage 3: playwright-builder — bake and patch `@playwright/mcp` offline bundle
# -----------------------------------------------------------------------------
FROM ${DEBIAN_IMAGE} AS playwright-builder
ARG PLAYWRIGHT_MCP_VERSION=0.0.83
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /opt/playwright-mcp
RUN printf '{"name":"krewos-browser-mcp","private":true}\n' > package.json \
    && /usr/local/bin/bun add --exact "@playwright/mcp@${PLAYWRIGHT_MCP_VERSION}" \
    && rm -rf /root/.bun
COPY deploy/browser/krewosAgentPool.js /opt/playwright-mcp/krewosAgentPool.js
COPY deploy/browser/obsidian-theme /opt/playwright-mcp/obsidian-theme
COPY deploy/browser/patch-playwright-mcp.js /tmp/patch-playwright-mcp.js
RUN sed -i 's/\r$//' /opt/playwright-mcp/krewosAgentPool.js /opt/playwright-mcp/obsidian-theme/manifest.json /tmp/patch-playwright-mcp.js \
    && /usr/local/bin/bun /tmp/patch-playwright-mcp.js \
    && rm -f /tmp/patch-playwright-mcp.js \
    && chmod -R a+rX /opt/playwright-mcp

# -----------------------------------------------------------------------------
# Stage 4: rootfs-builder — sculpt Debian 13 (Trixie) runtime slice for Distroless
# -----------------------------------------------------------------------------
FROM ${DEBIAN_IMAGE} AS rootfs-builder
ARG MCP_UID=10001
ARG MCP_GID=10001
ARG BROWSER_UID=10002
ARG BROWSER_GID=10002
ARG BREW_UID=10003
ARG BREW_GID=10003
ARG NGINX_UID=10004
ARG NGINX_GID=10004

COPY --from=uv /uv /uvx /usr/local/bin/
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun

# Install runtime + C/C++ build packages and `-dev` libraries, create system identities
# (10001=mcp, 10002=browser, 10003=linuxbrew, 10004=nginx; agent sandboxes run under numeric
# UIDs/GIDs 20001+ without /etc/passwd entries), and purge package managers, Python/websockify,
# admin tools, and setuid/setgid bits in a single layer so multi-arch builds never commit purged
# packages to BuildKit/GHA cache.
RUN ln -sf /usr/local/bin/bun /usr/local/bin/bunx \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        bash-completion \
        binutils \
        ca-certificates \
        chromium \
        cmake \
        curl \
        dbus-x11 \
        file \
        fontconfig \
        fonts-dejavu-core \
        fonts-liberation \
        fonts-noto-color-emoji \
        fonts-noto-core \
        g++ \
        gcc \
        git \
        libbz2-dev \
        libc6-dev \
        libclang-dev \
        libcurl4-openssl-dev \
        libffi-dev \
        libgit2-dev \
        liblz4-dev \
        liblzma-dev \
        libpq-dev \
        libsqlite3-dev \
        libssh2-1-dev \
        libssl-dev \
        libudev-dev \
        libzstd-dev \
        linux-libc-dev \
        make \
        mold \
        nginx-light \
        ninja-build \
        novnc \
        openbox \
        openssl \
        pkg-config \
        pkgconf \
        procps \
        protobuf-compiler \
        tigervnc-standalone-server \
        tini \
        util-linux \
        x11-utils \
        zlib1g-dev \
    && rm -rf /var/lib/apt/lists/* \
    && LIBCLANG_DIR="$(dirname "$(find /usr/lib/llvm-* -name 'libclang*.so*' \( -type f -o -type l \) | head -n 1)")" \
    && test -n "${LIBCLANG_DIR}" \
    && ln -sfn "${LIBCLANG_DIR}" /usr/lib/krewos-libclang \
    && install -d -m 0755 /usr/local/bin \
    && printf '#!/bin/sh\nexec /usr/bin/cc -fuse-ld=mold "$@"\n' > /usr/local/bin/krewos-cc-mold \
    && chmod 0755 /usr/local/bin/krewos-cc-mold \
    && groupadd --gid "${MCP_GID}" mcp \
    && useradd --uid "${MCP_UID}" --gid "${MCP_GID}" --home-dir /var/cache/krewos-mcp \
        --no-create-home --shell /usr/sbin/nologin mcp \
    && groupadd --gid "${BROWSER_GID}" browser \
    && useradd --uid "${BROWSER_UID}" --gid "${BROWSER_GID}" --home-dir /var/lib/krewos-browser \
        --no-create-home --shell /usr/sbin/nologin browser \
    && groupadd --gid "${BREW_GID}" linuxbrew \
    && useradd --uid "${BREW_UID}" --gid "${BREW_GID}" --home-dir /home/linuxbrew \
        --no-create-home --shell /bin/bash linuxbrew \
    && groupadd --gid "${NGINX_GID}" nginx \
    && useradd --uid "${NGINX_UID}" --gid "${NGINX_GID}" --home-dir /tmp/krewos-nginx \
        --no-create-home --shell /usr/sbin/nologin nginx \
    && install -d -m 0700 -o root -g root /var/lib/krewos /var/lib/krewos/tls \
    && install -d -m 0700 -o mcp -g mcp /var/cache/krewos-mcp \
    && install -d -m 0750 -o browser -g browser \
        /var/lib/krewos-browser \
        /var/lib/krewos-browser/profiles \
        /var/lib/krewos-browser/run \
    && install -d -m 1775 -o root -g browser /workspace-stage/workspace \
    && install -d -m 0775 -o browser -g browser /workspace-stage/workspace/downloads \
    && install -d -m 0755 /app /etc/fonts /usr/share/novnc \
    && dpkg --purge --force-all \
        python3 python3-minimal libpython3-stdlib python3-novnc python3-websockify websockify 2>/dev/null || true \
    && rm -rf \
        /var/lib/apt \
        /var/lib/dpkg \
        /var/cache/apt \
        /var/log/apt \
        /var/log/dpkg.log \
        /etc/apt \
        /etc/dpkg \
        /etc/nginx/sites-enabled \
        /etc/nginx/sites-available \
        /usr/bin/apt* \
        /usr/bin/dpkg* \
        /usr/sbin/dpkg* \
        /usr/lib/apt \
        /usr/lib/dpkg \
        /usr/bin/python* \
        /usr/lib/python* \
        /usr/share/python* \
        /usr/bin/websockify* \
        /usr/sbin/useradd \
        /usr/sbin/usermod \
        /usr/sbin/userdel \
        /usr/sbin/groupadd \
        /usr/sbin/groupmod \
        /usr/sbin/groupdel \
        /usr/sbin/adduser \
        /usr/sbin/deluser \
        /usr/sbin/addgroup \
        /usr/sbin/delgroup \
        /usr/sbin/chpasswd \
        /usr/sbin/chgpasswd \
        /usr/sbin/newusers \
        /usr/bin/passwd \
        /usr/bin/chage \
        /usr/bin/chfn \
        /usr/bin/chsh \
        /usr/bin/gpasswd \
        /usr/bin/newgrp \
        /usr/bin/su \
        /usr/bin/login \
        /usr/bin/mount \
        /usr/bin/umount \
        /usr/share/doc \
        /usr/share/man \
        /usr/share/info \
    && find / -xdev -type f -perm /6000 -exec chmod a-s {} + 2>/dev/null || true \
    && rm -f /var/lock /var/run \
    && mkdir -p /var/lock /var/run

RUN cat <<'EOF' > /etc/fonts/local.conf
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <match target="font">
    <edit name="antialias" mode="assign"><bool>true</bool></edit>
    <edit name="hinting" mode="assign"><bool>true</bool></edit>
    <edit name="hintstyle" mode="assign"><const>hintslight</const></edit>
    <edit name="rgba" mode="assign"><const>rgb</const></edit>
    <edit name="lcdfilter" mode="assign"><const>lcddefault</const></edit>
    <edit name="embeddedbitmap" mode="assign"><bool>false</bool></edit>
  </match>
</fontconfig>
EOF
RUN fc-cache -f

# Clean Obsidian noVNC landing page using RFB directly (no orange sidebar) with
# dynamic remote resize (`resizeSession = true`) and bidirectional clipboard sync.
RUN cat <<'EOF' > /usr/share/novnc/index.html
<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>KrewOS Browser</title>
  <style>
    html, body {
      margin: 0;
      padding: 0;
      width: 100%;
      height: 100%;
      background: #06070a;
      color: #e8ebf7;
      font-family: system-ui, -apple-system, sans-serif;
      overflow: hidden;
    }
    #screen {
      width: 100vw;
      height: 100vh;
      display: flex;
      background: #06070a;
    }
  </style>
</head>
<body>
  <div id="screen"></div>
  <script type="module">
    import RFB from "./core/rfb.js";

    const screen = document.getElementById("screen");
    const proto = window.location.protocol === "https:" ? "wss" : "ws";
    const wsUrl = `${proto}://${window.location.host}/browser/websockify`;

    let rfb = null;
    let lastClipboardText = "";

    const XK_Control_L = 0xffe3;
    const MAC_KEY_MAP = {
      c: [0x0063, "KeyC"],
      x: [0x0078, "KeyX"],
      a: [0x0061, "KeyA"],
      z: [0x007a, "KeyZ"],
    };

    function pushToRemoteClipboard(text) {
      if (!rfb || typeof text !== "string" || !text) return;
      lastClipboardText = text;
      try {
        rfb.clipboardPasteFrom(text);
      } catch (_) {}
    }

    function sendCtrlKeyCombo(keysym, code) {
      if (!rfb) return;
      try {
        rfb.sendKey(XK_Control_L, "ControlLeft", true);
        rfb.sendKey(keysym, code, true);
        rfb.sendKey(keysym, code, false);
        rfb.sendKey(XK_Control_L, "ControlLeft", false);
      } catch (_) {}
    }

    function connect() {
      rfb = new RFB(screen, wsUrl, { shared: true });
      rfb.qualityLevel = 9;
      rfb.compressionLevel = 1;
      rfb.resizeSession = true;
      rfb.scaleViewport = true;
      rfb.clipViewport = false;
      rfb.background = "#06070a";
      rfb.focusOnClick = true;

      rfb.addEventListener("connect", () => {
        try {
          if (window.parent && window.parent !== window) {
            window.parent.postMessage({ type: "krewos:browser-ready" }, window.location.origin);
          }
        } catch (_) {}
      });

      rfb.addEventListener("clipboard", async (event) => {
        const text = event.detail && typeof event.detail.text === "string" ? event.detail.text : "";
        if (!text) return;
        lastClipboardText = text;
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          try {
            await navigator.clipboard.writeText(text);
          } catch (_) {}
        }
        try {
          if (window.parent && window.parent !== window) {
            window.parent.postMessage(
              { type: "krewos:browser-clipboard", text },
              window.location.origin
            );
          }
        } catch (_) {}
      });

      rfb.addEventListener("disconnect", () => {
        rfb = null;
        window.setTimeout(connect, 1000);
      });
    }

    window.addEventListener("message", (event) => {
      if (event.origin && event.origin !== window.location.origin) return;
      const payload = event.data;
      if (payload && payload.type === "krewos:host-clipboard" && typeof payload.text === "string") {
        pushToRemoteClipboard(payload.text);
        sendCtrlKeyCombo(0x0076, "KeyV");
      }
    });

    window.addEventListener(
      "paste",
      (event) => {
        const text = event.clipboardData ? event.clipboardData.getData("text/plain") : "";
        if (text) {
          pushToRemoteClipboard(text);
          sendCtrlKeyCombo(0x0076, "KeyV");
          event.preventDefault();
        }
      },
      true
    );

    window.addEventListener(
      "keydown",
      (event) => {
        if (event.altKey || event.shiftKey) return;
        const key = (event.key || "").toLowerCase();
        if ((event.ctrlKey || event.metaKey) && (key === "j" || key === "`")) {
          event.stopImmediatePropagation();
          event.preventDefault();
          try {
            if (window.parent && window.parent !== window) {
              window.parent.postMessage(
                { type: "krewos:toggle-panel", shortcut: key },
                window.location.origin
              );
            }
          } catch (_) {}
          return;
        }
        if (!rfb) return;

        if (event.metaKey && !event.ctrlKey && Object.prototype.hasOwnProperty.call(MAC_KEY_MAP, key)) {
          event.stopImmediatePropagation();
          event.preventDefault();
          const [keysym, code] = MAC_KEY_MAP[key];
          sendCtrlKeyCombo(keysym, code);
        }
      },
      true
    );

    connect();
  </script>
</body>
</html>
EOF

COPY --chmod=0644 deploy/nginx/nginx.conf /etc/nginx/nginx.conf
COPY --chmod=0644 mcp.json /app/mcp.json
COPY --chmod=0644 LICENSE NOTICE /usr/share/doc/krewos/
RUN sed -i 's/\r$//' /etc/nginx/nginx.conf /app/mcp.json /etc/fonts/local.conf /usr/share/novnc/index.html

# -----------------------------------------------------------------------------
# Stage 5: runtime — hardened `gcr.io/distroless/cc-debian13` image
# -----------------------------------------------------------------------------
FROM ${DISTROLESS_IMAGE} AS runtime

ARG MCP_UID=10001
ARG MCP_GID=10001
ARG BROWSER_UID=10002
ARG BROWSER_GID=10002
ARG BREW_UID=10003
ARG BREW_GID=10003
ARG NGINX_UID=10004
ARG NGINX_GID=10004
ARG AGENT_UID=20001

COPY --from=rootfs-builder /etc /etc
COPY --from=rootfs-builder /usr /usr
COPY --from=rust-toolchain /rust-sdk/usr/local /usr/local
COPY --from=rootfs-builder /var /var
COPY --from=rootfs-builder /app /app
COPY --from=rootfs-builder /workspace-stage/ /
COPY --from=brew-builder --chown=10003:10003 /home/linuxbrew /home/linuxbrew
COPY --from=playwright-builder /opt/playwright-mcp /opt/playwright-mcp
COPY --from=rust-builder /usr/local/bin/krewos /usr/local/bin/krewos

USER 0:0
WORKDIR /app
ENV HOME=/root \
    PATH=/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    LANG=C.UTF-8 \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/krewos-cc-mold \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=/usr/local/bin/krewos-cc-mold \
    LIBCLANG_PATH=/usr/lib/krewos-libclang \
    GTK_THEME=Adwaita:dark \
    DISPLAY=:99 \
    LEPTOS_OUTPUT_NAME=krewos \
    LEPTOS_ENV=PROD \
    LEPTOS_SITE_ADDR=127.0.0.1:3000 \
    KREWOS_CONTAINER_MODE=1 \
    KREWOS_BROWSER_ENABLED=1 \
    KREWOS_DATA_DIR=/var/lib/krewos \
    XDG_CACHE_HOME=/var/cache/krewos-mcp \
    UV_CACHE_DIR=/var/cache/krewos-mcp/uv \
    UV_TOOL_DIR=/var/cache/krewos-mcp/uv-tools \
    UV_PYTHON_INSTALL_DIR=/var/cache/krewos-mcp/uv-python \
    BUN_INSTALL=/var/cache/krewos-mcp/bun \
    BUN_INSTALL_CACHE_DIR=/var/cache/krewos-mcp/bun-cache \
    KREWOS_SHELL_EXEC=1 \
    KREWOS_SHELL_EXEC_UID=${AGENT_UID} \
    KREWOS_SHELL_EXEC_GID=${BROWSER_GID} \
    KREWOS_MCP_UID=${MCP_UID} \
    KREWOS_MCP_GID=${MCP_GID} \
    KREWOS_BROWSER_UID=${BROWSER_UID} \
    KREWOS_BROWSER_GID=${BROWSER_GID} \
    KREWOS_BREW_UID=${BREW_UID} \
    KREWOS_BREW_GID=${BREW_GID} \
    KREWOS_NGINX_UID=${NGINX_UID} \
    KREWOS_NGINX_GID=${NGINX_GID} \
    KREWOS_SHELL_EXEC_WORKSPACE=/workspace

EXPOSE 8080 8443
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD ["/usr/bin/curl", "-fsS", "http://127.0.0.1:3000/api/health"]

# tini as PID 1 reaps orphaned agent and browser child processes.
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/usr/local/bin/krewos"]
