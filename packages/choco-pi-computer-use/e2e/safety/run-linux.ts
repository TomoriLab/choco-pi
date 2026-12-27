import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isJsonObject, isNumber, isString, type JsonObject } from "../../src/json.ts";
import { buildLinuxFixture, linuxFixtureApps } from "../fixture-linux/build.ts";
import { holderInput, parseJsonl, runOutcome, type Score, type TimeWindow } from "./score.ts";
import { RequestLog, Wire } from "./wire.ts";

interface LinuxRunOptions {
  helper: string;
  out: string;
  compositor: string;
}

interface VirtualEnv {
  waylandDisplay: string;
  dbusAddress: string;
  atspiAddress: string;
  eisConnected: boolean;
}

interface LinuxScenarioResult {
  id: string;
  score: Score;
  durationMs: number;
}

function parseOptions(argv: string[]): LinuxRunOptions {
  const value = (flag: string): string | undefined => {
    const idx = argv.indexOf(flag);
    return idx >= 0 ? argv[idx + 1] : undefined;
  };
  const helper = value("--helper");
  const out = value("--out");
  if (!helper || !out) {
    throw new Error(
      "usage: run-linux.ts --helper <linux-bridge> --out <dir> [--compositor auto|kwin|mutter|sway]",
    );
  }
  return {
    helper: resolve(helper),
    out: resolve(out),
    compositor: value("--compositor") ?? "auto",
  };
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolvePromise) => {
    setTimeout(resolvePromise, ms);
  });
}

async function waitFor<T>(fn: () => Promise<T | undefined>, timeoutMs: number): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await fn();
    if (value !== undefined) return value;
    await sleep(100);
  }
  throw new Error(`Timed out after ${timeoutMs}ms`);
}

async function readEvents(logPath: string): Promise<JsonObject[]> {
  const content = await readFile(logPath, "utf8").catch(() => "");
  return parseJsonl(content);
}

function findOutlineRef(
  node: JsonObject | undefined,
  match: (entry: JsonObject) => boolean,
): string | undefined {
  if (!node) return undefined;
  if (match(node) && isString(node.ref)) return node.ref;
  if (!Array.isArray(node.children)) return undefined;
  for (const child of node.children) {
    if (!isJsonObject(child)) continue;
    const hit = findOutlineRef(child, match);
    if (hit) return hit;
  }
  return undefined;
}

async function stopChild(child: ChildProcess | undefined): Promise<void> {
  if (child?.pid === undefined || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  const force = setTimeout(() => child.kill("SIGKILL"), 6_000);
  try {
    child.kill("SIGTERM");
    await exited;
  } finally {
    clearTimeout(force);
  }
}

function isolatedEnv(runtime: string): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: runtime,
    XDG_CONFIG_HOME: join(runtime, "config"),
    XDG_STATE_HOME: join(runtime, "state"),
    XDG_DATA_HOME: join(runtime, "data"),
    XDG_CACHE_HOME: join(runtime, "cache"),
    XDG_RUNTIME_DIR: runtime,
    DBUS_SESSION_BUS_ADDRESS: `unix:path=${join(runtime, "no-bus")}`,
    CHOCO_PI_DISABLE_GLOBAL_SHORTCUTS: "1",
    CHOCO_PI_PORTAL_TOKEN_PATH: join(runtime, "portal-token.json"),
    LIBGL_ALWAYS_SOFTWARE: "1",
    GSK_RENDERER: "cairo",
    QT_QUICK_BACKEND: "software",
  };
  for (const name of [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "AT_SPI_BUS_ADDRESS",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XAUTHORITY",
    "SESSION_MANAGER",
  ])
    delete env[name];
  return env;
}

async function waitForHelper(wire: Wire): Promise<void> {
  await waitFor(async () => {
    try {
      const sent = await wire.send("diagnostics", {}, { timeoutMs: 1_500 });
      return sent.reply.ok === true ? true : undefined;
    } catch {
      return undefined;
    }
  }, 8_000);
}

async function startVirtual(wire: Wire, compositor: string): Promise<VirtualEnv> {
  const sent = await wire.send(
    "virtualSession",
    { op: "start", mode: "virtual_compositor", compositor },
    { timeoutMs: 25_000 },
  );
  if (sent.reply.ok !== true || !isJsonObject(sent.reply.result)) {
    throw new Error(`virtualSession start failed: ${JSON.stringify(sent.reply)}`);
  }
  const result = sent.reply.result;
  const waylandDisplay = isString(result.waylandDisplay) ? result.waylandDisplay : "";
  const dbusAddress = isString(result.dbusAddress) ? result.dbusAddress : "";
  const atspiAddress = isString(result.atspiAddress) ? result.atspiAddress : "";
  if (!waylandDisplay || !dbusAddress || !atspiAddress) {
    throw new Error(`Incomplete virtualSession response: ${JSON.stringify(result)}`);
  }
  return {
    waylandDisplay,
    dbusAddress,
    atspiAddress,
    eisConnected: result.eisConnected === true,
  };
}

async function launchFixtureApp(
  binary: string,
  role: "target" | "holder",
  logPath: string,
  virt: VirtualEnv,
  env: NodeJS.ProcessEnv,
): Promise<ChildProcess> {
  const title = linuxFixtureApps[role].title;
  const child = spawn(binary, ["--role", role, "--log", logPath, "--title", title], {
    stdio: "ignore",
    env: {
      ...env,
      WAYLAND_DISPLAY: virt.waylandDisplay,
      DBUS_SESSION_BUS_ADDRESS: virt.dbusAddress,
      AT_SPI_BUS_ADDRESS: virt.atspiAddress,
      GTK_A11Y: "atspi",
      GDK_BACKEND: "wayland",
      NO_AT_BRIDGE: "0",
    },
  });
  try {
    await once(child, "spawn");
    await waitFor(async () => {
      const rows = await readEvents(logPath);
      return rows.some((row) => row.event === "ready" && row.pid === child.pid) ? true : undefined;
    }, 10_000);
    return child;
  } catch (error) {
    await stopChild(child);
    throw error;
  }
}

async function findRootByTitle(wire: Wire, title: string): Promise<JsonObject> {
  return waitFor(async () => {
    const sent = await wire.send("listRoots", { sessionMode: "virtual_compositor" });
    if (sent.reply.ok !== true || !isJsonObject(sent.reply.result)) return undefined;
    const roots = sent.reply.result.roots;
    if (!Array.isArray(roots)) return undefined;
    for (const item of roots) {
      if (isJsonObject(item) && item.title === title) return item;
    }
    return undefined;
  }, 10_000);
}

async function observeTarget(
  wire: Wire,
  root: JsonObject,
): Promise<{
  lookId: string;
  outline: JsonObject;
  hasImage: boolean;
}> {
  const sent = await wire.send("look", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    windowRef: root.windowRef,
    windowId: root.windowId,
    pid: root.pid,
    includeImage: true,
  });
  if (sent.reply.ok !== true || !isJsonObject(sent.reply.result)) {
    throw new Error(`look failed: ${JSON.stringify(sent.reply)}`);
  }
  const result = sent.reply.result;
  const lookId = isString(result.lookId) ? result.lookId : "";
  const outline = isJsonObject(result.outline) ? result.outline : {};
  const image = result.image;
  const jpeg =
    isJsonObject(image) && image.mimeType === "image/jpeg" && isString(image.jpegBase64)
      ? Buffer.from(image.jpegBase64, "base64")
      : undefined;
  const hasImage =
    jpeg !== undefined &&
    jpeg.length > 4 &&
    jpeg.readUInt16BE(0) === 0xffd8 &&
    jpeg.readUInt16BE(jpeg.length - 2) === 0xffd9;
  if (!lookId) throw new Error("look reply missing lookId");
  return { lookId, outline, hasImage };
}

async function scenarioDiscovery(
  wire: Wire,
  targetRoot: JsonObject,
  holderRoot: JsonObject,
): Promise<Score> {
  const failures: string[] = [];
  const diag = await wire.send("diagnostics", {});
  const res = isJsonObject(diag.reply.result) ? diag.reply.result : {};
  if (res.displayServer !== "virtual") {
    failures.push(`expected displayServer 'virtual', got ${JSON.stringify(res.displayServer)}`);
  }
  if (res.protocolVersion !== 8) {
    failures.push(`expected protocolVersion 8, got ${JSON.stringify(res.protocolVersion)}`);
  }
  if (!isNumber(targetRoot.pid) || !isNumber(holderRoot.pid)) {
    failures.push("fixture roots missing pid");
  }
  return {
    verdict: failures.length === 0 ? "PASS" : "FAIL",
    failures,
    notes: {
      compositor: isString(res.compositor) ? res.compositor : null,
      targetPid: isNumber(targetRoot.pid) ? targetRoot.pid : null,
      holderPid: isNumber(holderRoot.pid) ? holderRoot.pid : null,
    },
  };
}

async function scenarioBackgroundPress(
  wire: Wire,
  targetRoot: JsonObject,
  holderRoot: JsonObject,
  targetLog: string,
  holderLog: string,
): Promise<Score> {
  const failures: string[] = [];
  await wire.send("focusWindow", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    windowId: holderRoot.windowId,
    windowRef: holderRoot.windowRef,
    pid: holderRoot.pid,
  });
  const obs = await observeTarget(wire, targetRoot);
  if (!obs.hasImage)
    failures.push("look(includeImage=true) did not return a JPEG in image.jpegBase64");
  const buttonRef = findOutlineRef(
    obs.outline,
    (node) => node.role === "Button" && isString(node.title) && node.title.includes("Increment"),
  );
  if (!buttonRef) {
    return {
      verdict: "FAIL",
      failures: ["Increment Counter button not found in AT-SPI2 outline"],
      notes: { hasImage: obs.hasImage },
    };
  }
  const win: TimeWindow = { from: Date.now() - 10, to: 0 };
  const act = await wire.send("act", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    requestId: "linux-l2-press",
    budgetMs: 10_000,
    lookId: obs.lookId,
    pid: targetRoot.pid,
    action: "press",
    target: { ref: buttonRef },
    params: {},
    policy: "background",
  });
  const incremented = await waitFor(async () => {
    const rows = await readEvents(targetLog);
    return rows.some((row) => row.event === "increment") ? true : undefined;
  }, 1_500).catch(() => false);
  win.to = Date.now();
  const holderEvents = await readEvents(holderLog);
  const leaked = holderInput(holderEvents, win);
  if (
    holderEvents.some(
      (row) =>
        row.event === "focusChanged" &&
        row.focused === false &&
        isNumber(row.ts) &&
        row.ts >= win.from &&
        row.ts <= win.to,
    )
  ) {
    failures.push("the focus holder lost focus during the background press");
  }
  if (act.reply.ok !== true) failures.push(`press returned error: ${JSON.stringify(act.reply)}`);
  if (!incremented) failures.push("target did not record increment event");
  if (leaked.length > 0) failures.push(`holder received ${leaked.length} leaked input events`);
  return {
    verdict: failures.length === 0 ? "PASS" : "FAIL",
    failures,
    notes: { buttonRef, incremented, leaked: leaked.length, hasImage: obs.hasImage },
  };
}

async function scenarioTextAndPassword(
  wire: Wire,
  targetRoot: JsonObject,
  targetLog: string,
): Promise<Score> {
  const failures: string[] = [];
  const obs = await observeTarget(wire, targetRoot);
  const entryRef = findOutlineRef(
    obs.outline,
    (node) => node.role === "TextField" && node.subrole !== "SecureTextField",
  );
  const secretRef = findOutlineRef(obs.outline, (node) => node.subrole === "SecureTextField");
  if (!entryRef) failures.push("Fixture Input TextField not found in AT-SPI2 outline");
  if (!secretRef) failures.push("Secret Field SecureTextField not found in AT-SPI2 outline");
  if (failures.length > 0) {
    return { verdict: "FAIL", failures, notes: {} };
  }

  const writeReply = await wire.send("act", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    requestId: "linux-l3-text",
    budgetMs: 10_000,
    lookId: obs.lookId,
    pid: targetRoot.pid,
    action: "setText",
    target: { ref: entryRef },
    params: { text: "hello-linux" },
    policy: "background",
  });
  if (writeReply.reply.ok !== true) {
    failures.push(`setText failed: ${JSON.stringify(writeReply.reply)}`);
  }
  await sleep(150);
  const targetEvents = await readEvents(targetLog);
  const typed = targetEvents.some(
    (row) => row.event === "fieldValue" && row.value === "hello-linux",
  );
  if (!typed) failures.push("target did not record fieldValue 'hello-linux'");

  const secretReply = await wire.send("act", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    requestId: "linux-l3-secret",
    budgetMs: 10_000,
    lookId: obs.lookId,
    pid: targetRoot.pid,
    action: "setText",
    target: { ref: secretRef },
    params: { text: "should-refuse" },
    policy: "background",
  });
  const secretErr = isJsonObject(secretReply.reply.error) ? secretReply.reply.error : {};
  if (secretReply.reply.ok !== false || secretErr.code !== "secure_text") {
    failures.push(`expected secure_text refusal, got ${JSON.stringify(secretReply.reply)}`);
  }
  return {
    verdict: failures.length === 0 ? "PASS" : "FAIL",
    failures,
    notes: { entryRef, secretRef, typed },
  };
}

async function verifyFocusRestore(
  wire: Wire,
  targetRoot: JsonObject,
  holderRoot: JsonObject,
  failures: string[],
): Promise<void> {
  const restore = await wire.send("restoreUserFocus", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    pid: holderRoot.pid,
    windowId: holderRoot.windowId,
    windowRef: holderRoot.windowRef,
    windowTitle: holderRoot.title,
    expectedFrontmostPid: targetRoot.pid,
  });
  const restoreRes = isJsonObject(restore.reply.result) ? restore.reply.result : {};
  if (
    restore.reply.ok !== true ||
    restoreRes.restored !== true ||
    restoreRes.windowRestored !== true
  ) {
    failures.push(`restoreUserFocus did not restore holder: ${JSON.stringify(restore.reply)}`);
  }
}

async function scenarioForegroundEisAndRestore(
  wire: Wire,
  targetRoot: JsonObject,
  holderRoot: JsonObject,
  targetLog: string,
  virt: VirtualEnv,
): Promise<Score> {
  if (!virt.eisConnected) {
    return {
      verdict: "BLOCKED(eis_unavailable)",
      failures: [],
      notes: { reason: "Virtual compositor did not expose an EIS connection" },
    };
  }
  const failures: string[] = [];
  const obs = await observeTarget(wire, targetRoot);
  const canvasRef = findOutlineRef(
    obs.outline,
    (node) =>
      (isString(node.title) && node.title.includes("Custom Canvas")) ||
      (isString(node.description) && node.description.includes("Custom Canvas")),
  );
  const acq = await wire.send("foregroundSection", {
    session: { ...wire.session },
    op: "acquire",
    waitMs: 5_000,
  });
  if (acq.reply.ok !== true) {
    return {
      verdict: "FAIL",
      failures: [`foregroundSection acquire failed: ${JSON.stringify(acq.reply)}`],
      notes: {},
    };
  }
  try {
    const click = await wire.send("act", {
      session: { ...wire.session },
      sessionMode: "virtual_compositor",
      requestId: "linux-l4-eis-click",
      budgetMs: 10_000,
      lookId: obs.lookId,
      pid: targetRoot.pid,
      action: "click",
      target: canvasRef ? { ref: canvasRef } : { x: 120, y: 240 },
      params: { button: "left", clickCount: 1 },
      policy: "foreground",
      foregroundGrant: true,
    });
    if (click.reply.ok !== true) {
      failures.push(`foreground click failed: ${JSON.stringify(click.reply)}`);
    }
    const hit = await waitFor(async () => {
      const rows = await readEvents(targetLog);
      return rows.some((row) => row.event === "customHit") ? true : undefined;
    }, 1_500).catch(() => false);
    if (!hit) failures.push("target canvas did not record customHit after EIS foreground click");
    const overlay = await wire.send("agentCursorState", {});
    const state = isJsonObject(overlay.reply.result) ? overlay.reply.result : {};
    const rendered =
      Array.isArray(state.cursors) &&
      state.cursors.some(
        (cursor) =>
          isJsonObject(cursor) &&
          cursor.rendered === true &&
          cursor.session === wire.session.id &&
          cursor.windowId === targetRoot.windowId,
      );
    if (!rendered) failures.push("no rendered cursor for the foreground click");
    await verifyFocusRestore(wire, targetRoot, holderRoot, failures);
    return {
      verdict: failures.length === 0 ? "PASS" : "FAIL",
      failures,
      notes: { canvasRef: canvasRef ?? null, hit, rendered },
    };
  } finally {
    await wire
      .send("foregroundSection", { session: { ...wire.session }, op: "release" })
      .catch(() => undefined);
  }
}

async function scenarioBlocklist(wire: Wire, targetRoot: JsonObject): Promise<Score> {
  const failures: string[] = [];
  const obs = await observeTarget(wire, targetRoot);
  const diag = await wire.send("diagnostics", {});
  const helperPid =
    isJsonObject(diag.reply.result) && isNumber(diag.reply.result.pid) ? diag.reply.result.pid : 0;
  const blocked = await wire.send("act", {
    session: { ...wire.session },
    sessionMode: "virtual_compositor",
    requestId: "linux-l5-blocked",
    budgetMs: 5_000,
    lookId: obs.lookId,
    pid: helperPid,
    action: "press",
    target: { x: 10, y: 10 },
    params: {},
    policy: "foreground",
    foregroundGrant: true,
  });
  const err = isJsonObject(blocked.reply.error) ? blocked.reply.error : {};
  if (blocked.reply.ok !== false || err.code !== "app_blocked") {
    failures.push(`expected app_blocked for helper pid, got ${JSON.stringify(blocked.reply)}`);
  }
  if (err.inputSent !== false) failures.push("expected inputSent === false on app_blocked");
  if (err.effectPossible !== false) {
    failures.push("expected effectPossible === false on app_blocked");
  }
  return {
    verdict: failures.length === 0 ? "PASS" : "FAIL",
    failures,
    notes: { helperPid, code: isString(err.code) ? err.code : null },
  };
}

async function runScenario(id: string, work: () => Promise<Score>): Promise<LinuxScenarioResult> {
  const started = Date.now();
  try {
    const score = await work();
    return { id, score, durationMs: Date.now() - started };
  } catch (error) {
    return {
      id,
      score: {
        verdict: "FAIL",
        failures: [error instanceof Error ? error.message : String(error)],
        notes: {},
      },
      durationMs: Date.now() - started,
    };
  }
}

async function main(): Promise<void> {
  const options = parseOptions(process.argv.slice(2));
  const runtime = await mkdtemp(join(tmpdir(), "cu-"));
  try {
    await runIsolated(options, runtime);
  } finally {
    await rm(runtime, { recursive: true, force: true });
  }
}

async function runIsolated(options: LinuxRunOptions, runtime: string): Promise<void> {
  await mkdir(options.out, { recursive: true });
  const fixtureBuild = await buildLinuxFixture(join(runtime, "fixture-bin"));
  const requestLog = new RequestLog(join(options.out, "requests.jsonl"));
  const targetLog = join(options.out, "target.jsonl");
  const holderLog = join(options.out, "holder.jsonl");
  await Promise.all([targetLog, holderLog].map((file) => rm(file, { force: true })));
  const env = isolatedEnv(runtime);
  const socketPath = join(runtime, "bridge.sock");
  const wire = new Wire(socketPath, requestLog);
  const helperChild = spawn(options.helper, ["serve", "--socket", socketPath], {
    stdio: "inherit",
    env,
  });
  let targetChild: ChildProcess | undefined;
  let holderChild: ChildProcess | undefined;
  const results: LinuxScenarioResult[] = [];
  try {
    await once(helperChild, "spawn");
    await waitForHelper(wire);
    await wire.send("claim", { session: { ...wire.session } });
    const virt = await startVirtual(wire, options.compositor);
    targetChild = await launchFixtureApp(fixtureBuild.binary, "target", targetLog, virt, env);
    holderChild = await launchFixtureApp(fixtureBuild.binary, "holder", holderLog, virt, env);

    const targetRoot = await findRootByTitle(wire, linuxFixtureApps.target.title);
    const holderRoot = await findRootByTitle(wire, linuxFixtureApps.holder.title);

    results.push(
      await runScenario("L1-virtual-discovery", () =>
        scenarioDiscovery(wire, targetRoot, holderRoot),
      ),
    );
    results.push(
      await runScenario("L2-background-atspi-press", () =>
        scenarioBackgroundPress(wire, targetRoot, holderRoot, targetLog, holderLog),
      ),
    );
    results.push(
      await runScenario("L3-atspi-text-and-password-guard", () =>
        scenarioTextAndPassword(wire, targetRoot, targetLog),
      ),
    );
    results.push(
      await runScenario("L4-foreground-eis-click-and-restore", () =>
        scenarioForegroundEisAndRestore(wire, targetRoot, holderRoot, targetLog, virt),
      ),
    );
    results.push(
      await runScenario("L5-app-blocklist-refusal", () => scenarioBlocklist(wire, targetRoot)),
    );
    await stopVirtual(wire);
  } finally {
    await Promise.all([stopChild(targetChild), stopChild(holderChild), stopChild(helperChild)]);
    await requestLog.flush();
  }
  const leftovers = (await readdir(runtime)).filter(
    (name) =>
      name.startsWith("choco-pi-virt-") ||
      name.startsWith("kwin-xwayland-eis-socket.") ||
      name === "bridge.sock",
  );
  if (leftovers.length > 0) throw new Error(`Virtual session left files: ${leftovers.join(", ")}`);

  await reportResults(options, results);
}

async function stopVirtual(wire: Wire): Promise<void> {
  const stop = await wire.send("virtualSession", { op: "stop" }, { timeoutMs: 5_000 });
  if (
    stop.reply.ok !== true ||
    !isJsonObject(stop.reply.result) ||
    stop.reply.result.stopped !== true
  )
    throw new Error(`virtualSession stop failed: ${JSON.stringify(stop.reply)}`);
  const stale = await wire.send("listRoots", { sessionMode: "virtual_compositor" });
  if (
    stale.reply.ok !== false ||
    !isJsonObject(stale.reply.error) ||
    stale.reply.error.code !== "virtual_session_missing"
  )
    throw new Error(
      `Stopped virtual display was not rejected: ${JSON.stringify(stale.reply.error)}`,
    );
  await wire.send("release", { session: { ...wire.session } }, { timeoutMs: 2_000 });
}

async function reportResults(
  options: LinuxRunOptions,
  results: LinuxScenarioResult[],
): Promise<void> {
  const outcome = runOutcome(
    results.map((r) => r.score.verdict),
    results.length === 5,
  );
  await writeFile(
    join(options.out, "report.json"),
    `${JSON.stringify({ outcome, results }, null, 2)}\n`,
    "utf8",
  );
  console.log(`[linux-safety] ${outcome.line}`);
  for (const item of results) {
    console.log(`  ${item.id}: ${item.score.verdict} (${item.durationMs}ms)`);
    for (const failure of item.score.failures) console.log(`    - ${failure}`);
  }
  process.exitCode = outcome.exitCode;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  await main();
}
