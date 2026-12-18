"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { EventEmitter } = require("node:events");

const pool = require("./krewosAgentPool.js");

test("validateBrowserToolArguments blocks forbidden URLs in rawArguments.url", () => {
  const ws = os.tmpdir();
  for (const blocked of [
    "file:///etc/passwd",
    "file:///workspace/other/secret.txt",
    "view-source:file:///etc/passwd",
    "chrome://settings",
    "http://127.0.0.1:8931/mcp",
    "http://127.0.0.1:3000/api/agents",
    "http://127.0.0.1:9222/json",
    "http://169.254.169.254/latest/meta-data/",
  ]) {
    const err = pool.validateBrowserToolArguments("browser_navigate", { url: blocked }, ws);
    assert.ok(err, `expected ${blocked} to be blocked`);
  }

  for (const allowed of [
    "https://example.com/login",
    "http://127.0.0.1:5173/",
    "http://localhost:4000/app",
    "about:blank",
  ]) {
    const err = pool.validateBrowserToolArguments("browser_navigate", { url: allowed }, ws);
    assert.equal(err, null, `expected ${allowed} to be allowed, got: ${err}`);
  }
});

test("validateWorkspaceFilePath enforces workspace boundary, prefix boundary, and protected files", () => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "krewos-pool-test-"));
  try {
    const agentWs = path.join(base, "agent1");
    const evilSiblingWs = path.join(base, "agent1_evil");
    fs.mkdirSync(agentWs);
    fs.mkdirSync(evilSiblingWs);
    const validFile = path.join(agentWs, "notes.txt");
    fs.writeFileSync(validFile, "hello");
    const evilFile = path.join(evilSiblingWs, "secret.txt");
    fs.writeFileSync(evilFile, "secret");

    assert.equal(pool.validateWorkspaceFilePath("notes.txt", agentWs, { mustExist: true }), null);
    assert.equal(pool.validateWorkspaceFilePath(validFile, agentWs, { mustExist: true }), null);
    assert.equal(
      pool.validateWorkspaceFilePath(path.join("shots", "page.png"), agentWs, { mustExist: false }),
      null
    );

    assert.ok(pool.validateWorkspaceFilePath("", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(".", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(agentWs, agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath("../agent1_evil/secret.txt", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(evilFile, agentWs, { mustExist: true }));
    assert.ok(pool.validateWorkspaceFilePath("/tmp/outside.png", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(".ssh/id_rsa", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(".env", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath(".git/config", agentWs, { mustExist: false }));
    assert.ok(pool.validateWorkspaceFilePath("missing.txt", agentWs, { mustExist: true }));
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});

test("validateBrowserToolArguments enforces filename/path/paths across all browser_* tools", () => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "krewos-tools-test-"));
  try {
    const agentWs = path.join(base, "agent1");
    fs.mkdirSync(agentWs);
    fs.writeFileSync(path.join(agentWs, "upload.txt"), "ok");

    for (const tool of [
      "browser_take_screenshot",
      "browser_snapshot",
      "browser_console_messages",
      "browser_network_requests",
      "browser_pdf_save",
    ]) {
      assert.equal(pool.validateBrowserToolArguments(tool, { filename: "out.txt" }, agentWs), null);
      assert.ok(
        pool.validateBrowserToolArguments(tool, { filename: "../escape.txt" }, agentWs),
        `${tool} must reject traversal filename`
      );
      assert.ok(
        pool.validateBrowserToolArguments(tool, { path: "../escape.txt" }, agentWs),
        `${tool} must reject traversal path`
      );
    }

    assert.equal(
      pool.validateBrowserToolArguments("browser_file_upload", { paths: ["upload.txt"] }, agentWs),
      null
    );
    assert.ok(
      pool.validateBrowserToolArguments("browser_file_upload", { paths: ["../secret.txt"] }, agentWs)
    );
    assert.ok(
      pool.validateBrowserToolArguments("browser_file_upload", { paths: "upload.txt" }, agentWs)
    );
    assert.equal(
      pool.validateBrowserToolArguments("browser_tabs", { filename: "../ignored" }, agentWs),
      null
    );
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});

test("validateWorkspaceFilePath rejects intermediate and leaf symlinks fail-closed", () => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "krewos-sym-test-"));
  try {
    const agentWs = path.join(base, "agent1");
    const otherWs = path.join(base, "agent2");
    fs.mkdirSync(agentWs);
    fs.mkdirSync(otherWs);
    const secretFile = path.join(otherWs, "secret.txt");
    fs.writeFileSync(secretFile, "secret");

    // Test junction / symlink directory traversal if supported.
    const linkDir = path.join(agentWs, "linked_dir");
    let dirLinked = false;
    try {
      fs.symlinkSync(otherWs, linkDir, "junction");
      dirLinked = true;
    } catch (_) {}
    if (dirLinked) {
      assert.ok(
        pool.validateWorkspaceFilePath("linked_dir/secret.txt", agentWs, { mustExist: true }),
        "intermediate symlinked directory must be rejected"
      );
      assert.ok(
        pool.validateWorkspaceFilePath("linked_dir/new_shot.png", agentWs, { mustExist: false }),
        "new filename under symlinked directory must be rejected"
      );
    }

    // Deterministic leaf-symlink + intermediate-symlink test via lstatSync stub.
    const realTarget = path.join(agentWs, "real.png");
    const leafLink = path.join(agentWs, "leaf_link.png");
    fs.writeFileSync(realTarget, "png");
    const origLstat = fs.lstatSync;
    fs.lstatSync = (p) => {
      if (path.normalize(String(p)) === path.normalize(leafLink)) {
        return {
          isSymbolicLink: () => true,
          isDirectory: () => false,
          isFile: () => false,
        };
      }
      return origLstat(p);
    };
    try {
      const leafErr = pool.validateWorkspaceFilePath("leaf_link.png", agentWs, { mustExist: false });
      assert.ok(leafErr, "existing leaf symlink must be rejected even when mustExist=false");
      assert.match(leafErr, /symbolic link/i);
    } finally {
      fs.lstatSync = origLstat;
    }

    // EACCES / non-ENOENT stat failure must fail closed.
    const deniedFile = path.join(agentWs, "eacces.png");
    fs.lstatSync = (p) => {
      if (path.normalize(String(p)) === path.normalize(deniedFile)) {
        const e = new Error("EACCES");
        e.code = "EACCES";
        throw e;
      }
      return origLstat(p);
    };
    try {
      const eaccesErr = pool.validateWorkspaceFilePath("eacces.png", agentWs, { mustExist: false });
      assert.ok(eaccesErr, "EACCES during lstatSync must fail closed");
    } finally {
      fs.lstatSync = origLstat;
    }
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});

test("attachFrameNavigationGuard redirects forbidden framenavigated URLs to about:blank", async () => {
  const gotos = [];
  const mainFrame = {
    url: () => "file:///workspace/agent2/secret.txt",
    goto: async (u) => gotos.push(["frame", u]),
  };
  const page = new EventEmitter();
  page.mainFrame = () => mainFrame;
  page.goto = async (u) => gotos.push(["page", u]);

  pool.attachFrameNavigationGuard(page);

  // Allowed URL should not trigger redirect.
  page.emit("framenavigated", { url: () => "https://example.com/", goto: async (u) => gotos.push(["ok", u]) });
  page.emit("framenavigated", { url: () => "about:blank", goto: async (u) => gotos.push(["blank", u]) });
  assert.equal(gotos.length, 0);

  // Forbidden mainFrame navigation should redirect page to about:blank.
  page.emit("framenavigated", mainFrame);
  // Forbidden subframe navigation should redirect frame to about:blank.
  page.emit("framenavigated", {
    url: () => "chrome://settings",
    goto: async (u) => gotos.push(["subframe", u]),
  });

  assert.deepEqual(gotos, [
    ["page", "about:blank"],
    ["subframe", "about:blank"],
  ]);
});

test("resolveCall fails early with isError when URL or filename validation fails", async () => {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "krewos-resolvecall-"));
  try {
    const agentWs = path.join(base, "agent1");
    fs.mkdirSync(agentWs);
    const res = await pool.resolveCall(
      "browser_take_screenshot",
      {
        filename: "../escape.png",
        _meta: { agent_id: "agent1", cwd: agentWs },
      },
      {},
      {},
      {}
    );
    assert.ok(res.earlyResponse);
    assert.equal(res.earlyResponse.isError, true);

    const navRes = await pool.resolveCall(
      "browser_navigate",
      {
        url: "file:///etc/passwd",
        _meta: { agent_id: "agent1", cwd: agentWs },
      },
      {},
      {},
      {}
    );
    assert.ok(navRes.earlyResponse);
    assert.equal(navRes.earlyResponse.isError, true);
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});
