"use strict";
const fs = require("fs");
const p = "/opt/playwright-mcp/node_modules/playwright-core/lib/coreBundle.js";
let src = fs.readFileSync(p, "utf8");

const outTarget = "return await outputFile(this.options, baseName, options);";
const outReplacement = [
  "if ((template.prefix === \"download\" || template.prefix === \"page\") && this._clientWorkspace) {",
  "  const targetRel = template.prefix === \"page\" ? import_path46.default.join(\".playwright-mcp\", baseName) : baseName;",
  "  const resolvedFile = await workspaceFile(this.options, targetRel, this._clientWorkspace);",
  "  await import_fs52.default.promises.mkdir(import_path46.default.dirname(resolvedFile), { recursive: true });",
  "  return resolvedFile;",
  "}",
  outTarget,
].join("\n        ");

const cwdTarget = "const cwd = rawArguments._meta?.cwd;";
const cwdReplacement = [
  "const cwd = rawArguments._meta?.cwd;",
  "if (cwd)",
  "  context._clientWorkspace = cwd;",
].join("\n        ");

const cdpAcceptTarget = "...options.noDefaults ? { acceptDownloads: \"internal-browser-default\" } : {}";
const cdpAcceptReplacement = "acceptDownloads: \"accept\"";

const cdpLocalTarget = "noDefaults: true,\n    artifactsDir";
const cdpLocalReplacement = "noDefaults: true,\n    isLocal: true,\n    artifactsDir";

const cdpPipeTarget = "  async _connectOverCDPInternal(progress2, endpointURL, options, onClose) {";
const cdpPipeReplacement = [
  "  async _connectOverCDPInternal(progress2, endpointURL, options, onClose) {",
  "    if (typeof endpointURL === \"string\" && endpointURL.startsWith(\"pipe://\") && globalThis.__krewosCdpPipes?.has(endpointURL)) {",
  "      const pipes = globalThis.__krewosCdpPipes.get(endpointURL);",
  "      globalThis.__krewosCdpPipes.delete(endpointURL);",
  "      const chromeTransport = new PipeTransport2(pipes.write, pipes.read);",
  "      const closeAndWait = async () => { try { pipes.write.end(); pipes.read.destroy(); } catch {} };",
  "      return this._connectOverCDPImpl(progress2, chromeTransport, closeAndWait, options, onClose);",
  "    }",
].join("\n");

const httpAuthTarget = "  httpServer.on(\"request\", async (req, res) => {";
const httpAuthReplacement = [
  "  httpServer.on(\"request\", async (req, res) => {",
  "    const expectedToken = process.env.KREWOS_BROWSER_MCP_TOKEN;",
  "    if (expectedToken) {",
  "      const provided = typeof req.headers[\"x-krewos-mcp-token\"] === \"string\" ? req.headers[\"x-krewos-mcp-token\"] : \"\";",
  "      const expBuf = Buffer.from(expectedToken, \"utf8\");",
  "      const gotBuf = Buffer.from(provided, \"utf8\");",
  "      if (expBuf.length !== gotBuf.length || !require(\"crypto\").timingSafeEqual(expBuf, gotBuf)) {",
  "        res.statusCode = 401;",
  "        res.end(\"Unauthorized\");",
  "        return;",
  "      }",
  "    }",
].join("\n");

const ariaRefTarget = "this._lastAriaSnapshotForQuery = ariaSnapshot;";
const ariaRefReplacement =
  "if (this._lastAriaSnapshotForQuery && this._lastAriaSnapshotForQuery.info) { for (const [k, v] of this._lastAriaSnapshotForQuery.info) { if (!ariaSnapshot.info.has(k) && v && v.element && v.element.isConnected) ariaSnapshot.info.set(k, v); } } this._lastAriaSnapshotForQuery = ariaSnapshot;";

const snapSectionTarget = [
  "            if (snapshotToFile) {",
  "              const suggestedFilename = this._includeSnapshotFileName === \"<auto>\" ? void 0 : this._includeSnapshotFileName;",
  "              const resolvedFile = await this.resolveClientOutputFile({ prefix: \"page\", ext: \"yml\", suggestedFilename }, \"Snapshot\");",
  "              await this._writeFile(resolvedFile, ariaSnapshot);",
  "              addSection(\"Snapshot\", [resolvedFile.printableLink]);",
  "            } else {",
  "              addSection(\"Snapshot\", [ariaSnapshot], \"yaml\");",
  "            }",
].join("\n");
const snapSectionReplacement = [
  "            const suggestedFilename = this._includeSnapshotFileName === \"<auto>\" ? void 0 : this._includeSnapshotFileName;",
  "            const resolvedFile = await this.resolveClientOutputFile({ prefix: \"page\", ext: \"yml\", suggestedFilename }, \"Snapshot\");",
  "            await this._writeFile(resolvedFile, ariaSnapshot);",
  "            if (this._includeSnapshotFileName) {",
  "              addSection(\"Snapshot\", [resolvedFile.printableLink]);",
  "            } else {",
  "              addSection(\"Snapshot\", [`# Snapshot file: ${resolvedFile.relativeName}\\n${ariaSnapshot}`], \"yaml\");",
  "            }",
].join("\n");

const budgetDirsTarget = [
  "        let entries;",
  "        try {",
  "          entries = await listFilesRecursive(dir);",
  "        } catch {",
  "          return;",
  "        }",
].join("\n");
const budgetDirsReplacement = [
  "        const dirs = [dir, ...(this._clientWorkspace ? [import_path47.default.join(this._clientWorkspace, \".playwright-mcp\")] : [])];",
  "        const entries = [];",
  "        for (const d of dirs) {",
  "          try {",
  "            entries.push(...await listFilesRecursive(d));",
  "          } catch {}",
  "        }",
  "        if (!entries.length)",
  "          return;",
].join("\n");

const backendConstructTarget = [
  "        this._browserContext.once(\"close\", markDisconnected);",
  "        this._browserContext.browser()?.once(\"disconnected\", markDisconnected);",
].join("\n");
const backendConstructReplacement = [
  "        this._browserContext?.once(\"close\", markDisconnected);",
  "        this._browserContext?.browser()?.once(\"disconnected\", markDisconnected);",
].join("\n");

const backendInitTarget = [
  "      async initialize(clientInfo) {",
  "        this._sessionLog = this._config.saveSession ? await SessionLog.create(this._config, clientInfo.cwd) : void 0;",
  "        this._context = new Context(this._browserContext, {",
].join("\n");
const backendInitReplacement = [
  "      async initialize(clientInfo) {",
  "        this._clientInfo = clientInfo;",
  "        if (!this._browserContext) return;",
  "        this._sessionLog = this._config.saveSession ? await SessionLog.create(this._config, clientInfo.cwd) : void 0;",
  "        this._context = new Context(this._browserContext, {",
].join("\n");

const backendCallTarget = "        const context = this._context;";
const backendCallReplacement = [
  "        const poolRes = await require(\"/opt/playwright-mcp/krewosAgentPool.js\").resolveCall(name, rawArguments, this._config, this._clientInfo || { cwd: process.cwd() }, { playwright, Context, computeTracesDir });",
  "        if (poolRes.earlyResponse) return poolRes.earlyResponse;",
  "        const context = poolRes.context;",
].join("\n");

const factoryCreateTarget = [
  "      create: async (clientInfo) => {",
  "        if (useSharedBrowser && !sharedBrowserPromise) {",
].join("\n");
const factoryCreateReplacement = [
  "      create: async (clientInfo) => {",
  "        require(\"/opt/playwright-mcp/krewosAgentPool.js\").ensureHealthServer();",
  "        if (true) return new BrowserBackend(config, null, tools, {});",
  "        if (useSharedBrowser && !sharedBrowserPromise) {",
].join("\n");

const startServerTarget = "    await start(factory, config.server);";
const startServerReplacement = [
  "    require(\"/opt/playwright-mcp/krewosAgentPool.js\").ensureHealthServer();",
  "    await start(factory, config.server);",
].join("\n");

for (const [name, anchor] of [
  ["outTarget", outTarget],
  ["cwdTarget", cwdTarget],
  ["cdpAcceptTarget", cdpAcceptTarget],
  ["cdpLocalTarget", cdpLocalTarget],
  ["cdpPipeTarget", cdpPipeTarget],
  ["httpAuthTarget", httpAuthTarget],
  ["ariaRefTarget", ariaRefTarget],
  ["snapSectionTarget", snapSectionTarget],
  ["budgetDirsTarget", budgetDirsTarget],
  ["backendConstructTarget", backendConstructTarget],
  ["backendInitTarget", backendInitTarget],
  ["backendCallTarget", backendCallTarget],
  ["factoryCreateTarget", factoryCreateTarget],
  ["startServerTarget", startServerTarget],
]) {
  if (!src.includes(anchor)) {
    throw new Error(`Expected @playwright/mcp patch anchor not found in coreBundle.js: ${name}`);
  }
}

src = src
  .replace(outTarget, outReplacement)
  .replace(cwdTarget, cwdReplacement)
  .replace(cdpAcceptTarget, cdpAcceptReplacement)
  .replace(cdpLocalTarget, cdpLocalReplacement)
  .replace(cdpPipeTarget, cdpPipeReplacement)
  .replace(httpAuthTarget, httpAuthReplacement)
  .replace(ariaRefTarget, ariaRefReplacement)
  .replace(snapSectionTarget, snapSectionReplacement)
  .replace(budgetDirsTarget, budgetDirsReplacement)
  .replace(backendConstructTarget, backendConstructReplacement)
  .replace(backendInitTarget, backendInitReplacement)
  .replace(backendCallTarget, backendCallReplacement)
  .replace(factoryCreateTarget, factoryCreateReplacement)
  .replace(startServerTarget, startServerReplacement);

fs.writeFileSync(p, src, "utf8");
