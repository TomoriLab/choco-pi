import assert from "node:assert/strict";
import fs from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import {
  LINUX_SESSION_MODE_ENV,
  loadComputerUseConfig,
  VIRTUAL_COMPOSITOR_ENV,
  WAYLAND_VIRTUAL_INPUT_ENV,
} from "../src/config.ts";
import { isJsonObject, isString, type JsonObject } from "../src/json.ts";
import { createTestExtensionContext } from "./helpers/extension-context.ts";

const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "choco-pi-linux-p8-"));
const socketPath = path.join(tempDir, "helper.sock");
const dummyHelperPath = path.join(tempDir, "linux-bridge");
await fs.writeFile(dummyHelperPath, "#!/bin/sh\nexit 0\n", { mode: 0o755 });

process.env.PI_COMPUTER_USE_LINUX_HELPER_PATH = dummyHelperPath;
process.env.PI_CU_SOCKET_PATH = socketPath;

const { linuxBackend } = await import("../src/platform/linux/backend.ts");
const { ensureLinuxReady, manageLinuxGnomeExtension, resetLinuxPortalSession } =
  await import("../src/platform/linux/permissions.ts");

const REQUIRED_INVARIANTS = [
  "state-scoped-observations",
  "bounded-observation-history",
  "multi-root-forest",
  "progressive-disclosure",
  "atomic-physical-input",
  "concurrent-requests",
  "transactional-batching",
  "foreground-grant-enforced",
  "request-cancellation",
  "session-ownership",
  "owner-checked-cancel",
  "monotonic-deadlines",
  "verified-focus-restore",
  "owner-checked-app-blocklist",
  "local-pointer-evidence",
  "client-ancestry-blocklist",
  "hid-input-sent-on-every-error",
  "observed-window-destination",
  "post-release-destination-check",
  "path-segment-pointer-evidence",
  "editor-text-commit",
  "multi-session",
  "per-target-serialization",
  "exclusive-foreground-section",
  "session-scoped-looks",
  "layout-independent-text",
  "verified-text-entry",
  "looks-outlive-liveness",
];

interface MockState {
  displayServer: "wayland" | "x11" | "virtual";
  permissions: {
    accessibility: boolean;
    screenRecording: boolean;
    remoteDesktop: boolean;
  };
  requests: JsonObject[];
}

function mockDiagnosticsReply(state: MockState): JsonObject {
  return {
    ok: true,
    result: {
      protocolVersion: 8,
      architectureVersion: 1,
      invariants: REQUIRED_INVARIANTS,
      pid: process.pid,
      executablePath: dummyHelperPath,
      startedAt: Date.now() / 1000 + 1,
      os: "Linux x86_64",
      arch: process.arch,
      accessibility: state.permissions.accessibility,
      screenRecording: state.permissions.screenRecording,
      remoteDesktop: state.permissions.remoteDesktop,
      displayServer: state.displayServer,
      compositor: state.displayServer === "virtual" ? "kde-kwin-virtual" : "kde-kwin",
      portal: {
        remoteDesktop: true,
        screenCast: true,
        eis: true,
        eiText: true,
        persistMode: 2,
        appId: "dev.choco-pi.computer-use",
        attributionMethod: "systemd_scope",
      },
      gnomeExtension: "not_applicable",
    },
  };
}

function mockLookReply(): JsonObject {
  return {
    ok: true,
    result: {
      lookId: "look-linux-1",
      capturedAt: Date.now() / 1000,
      window: {
        windowId: 101,
        rootRef: "kwin:abc",
        kind: "window",
        framePoints: { x: 0, y: 0, w: 800, h: 600 },
        scaleFactor: 1,
        isModal: false,
        role: "Window",
        subrole: "",
      },
      outline: { ref: "w1", role: "Window", title: "Demo", children: [] },
      timings: { totalMs: 5 },
    },
  };
}

function mockCheckPermissionsReply(state: MockState): JsonObject {
  return {
    ok: true,
    result: {
      accessibility: state.permissions.accessibility,
      screenRecording: state.permissions.screenRecording,
      screenRecordingCapturable: state.permissions.screenRecording,
      remoteDesktop: state.permissions.remoteDesktop,
      gnomeExtension: "not_applicable",
      source: {
        attribution: "helper-app",
        attributionMethod: "systemd_scope",
        appId: "dev.choco-pi.computer-use",
        pid: process.pid,
      },
    },
  };
}

function handleMockCommand(state: MockState, req: JsonObject): JsonObject {
  const cmd = isString(req.cmd) ? req.cmd : "";
  if (cmd === "diagnostics") return mockDiagnosticsReply(state);
  if (cmd === "claim") return { ok: true, result: { claimed: true } };
  if (cmd === "release") return { ok: true, result: { released: true } };
  if (cmd === "virtualSession") {
    state.displayServer = "virtual";
    return { ok: true, result: { active: true, mode: "virtual_compositor", compositor: "kwin" } };
  }
  if (cmd === "checkPermissions") return mockCheckPermissionsReply(state);
  if (cmd === "look") return mockLookReply();
  if (cmd === "act") {
    return {
      ok: true,
      result: { outcome: "worked", performed: { grounding: "description", delivery: "ax" } },
    };
  }
  if (cmd === "resetPortalSession") {
    return { ok: true, result: { sessionClosed: true, tokenRemoved: true } };
  }
  if (cmd === "gnomeExtension") {
    return { ok: true, result: { status: "not_applicable", uuid: "computer-use@choco-pi.dev" } };
  }
  return { ok: true, result: {} };
}

function startMockServer(state: MockState): Promise<net.Server> {
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket) => {
      let buf = "";
      socket.on("data", (chunk: Buffer) => {
        buf += chunk.toString("utf8");
        while (buf.includes("\n")) {
          const idx = buf.indexOf("\n");
          const line = buf.slice(0, idx).trim();
          buf = buf.slice(idx + 1);
          if (!line) continue;
          const parsed: unknown = JSON.parse(line);
          if (!isJsonObject(parsed)) continue;
          state.requests.push(parsed);
          const reply = handleMockCommand(state, parsed);
          socket.write(`${JSON.stringify({ id: parsed.id, ...reply })}\n`);
        }
      });
    });
    server.once("error", reject);
    server.listen(socketPath, () => {
      resolve(server);
    });
  });
}

async function applyLinuxEnv(values: {
  waylandVirtualInput?: string;
  sessionMode?: string;
  virtualCompositor?: string;
}): Promise<void> {
  if (values.waylandVirtualInput === undefined) delete process.env[WAYLAND_VIRTUAL_INPUT_ENV];
  else process.env[WAYLAND_VIRTUAL_INPUT_ENV] = values.waylandVirtualInput;
  if (values.sessionMode === undefined) delete process.env[LINUX_SESSION_MODE_ENV];
  else process.env[LINUX_SESSION_MODE_ENV] = values.sessionMode;
  if (values.virtualCompositor === undefined) delete process.env[VIRTUAL_COMPOSITOR_ENV];
  else process.env[VIRTUAL_COMPOSITOR_ENV] = values.virtualCompositor;
  await loadComputerUseConfig(tempDir);
}

const mockState: MockState = {
  displayServer: "wayland",
  permissions: { accessibility: true, screenRecording: true, remoteDesktop: true },
  requests: [],
};
const server = await startMockServer(mockState);

test.after(async () => {
  await applyLinuxEnv({});
  await new Promise<void>((resolve) => {
    server.close(() => {
      resolve();
    });
  });
  await fs.rm(tempDir, { recursive: true, force: true });
});

test("linuxBackend classifies Linux browser names including .desktop ids", () => {
  assert.equal(linuxBackend.isBrowserApp("google-chrome-stable"), true);
  assert.equal(linuxBackend.isChromeFamilyApp("chromium-browser.desktop"), true);
  assert.equal(linuxBackend.isBrowserApp("firefox-esr"), true);
  assert.equal(linuxBackend.isChromeFamilyApp("firefox-esr"), false);
  assert.equal(linuxBackend.isBrowserApp("org.kde.kate"), false);
});

test("ensureLinuxReady enforces Wayland remoteDesktop permission and relaxes for virtual_compositor", async () => {
  const ctx = await createTestExtensionContext(tempDir);
  mockState.requests.length = 0;
  mockState.displayServer = "wayland";
  mockState.permissions = { accessibility: true, screenRecording: true, remoteDesktop: false };
  await applyLinuxEnv({ sessionMode: "live" });

  await assert.rejects(
    ensureLinuxReady(ctx, { lastPermissionCheckAt: 0 }),
    /Linux setup requires an interactive session/,
  );

  mockState.requests.length = 0;
  mockState.displayServer = "wayland";
  mockState.permissions = { accessibility: true, screenRecording: false, remoteDesktop: false };
  await applyLinuxEnv({ sessionMode: "virtual_compositor", virtualCompositor: "kwin" });

  const ready = await ensureLinuxReady(ctx, { lastPermissionCheckAt: 0 });
  assert.equal(ready.helperDiagnostics?.displayServer, "virtual");
  const startCall = mockState.requests.find((r) => r.cmd === "virtualSession");
  assert.ok(startCall);
  assert.equal(startCall.mode, "virtual_compositor");
  assert.equal(startCall.compositor, "kwin");
});

test("linuxBackend passes Linux config fields on observe, act, portal reset, and gnome extension", async () => {
  mockState.requests.length = 0;
  await applyLinuxEnv({
    waylandVirtualInput: "opt_in",
    sessionMode: "virtual_output",
    virtualCompositor: "sway",
  });

  await linuxBackend.observe({
    target: { rootRef: "kwin:abc" },
    readText: "auto",
  });
  const lookReq = mockState.requests.find((r) => r.cmd === "look");
  assert.ok(lookReq);
  assert.equal(lookReq.sessionMode, "virtual_output");
  assert.equal(lookReq.virtualCompositor, "sway");

  await linuxBackend.act({
    requestId: "req-linux-1",
    session: { id: "sess-linux-1", generation: 1 },
    budgetMs: 5_000,
    lookId: "look-linux-1",
    action: "press",
    target: { ref: "w1" },
    params: {},
    policy: "background",
  });
  const actReq = mockState.requests.find((r) => r.cmd === "act");
  assert.ok(actReq);
  assert.equal(actReq.waylandVirtualInput, "opt_in");
  assert.equal(actReq.sessionMode, "virtual_output");

  const reset = await resetLinuxPortalSession();
  assert.equal(reset.tokenRemoved, true);

  const ext = await manageLinuxGnomeExtension("status");
  assert.equal(ext.status, "not_applicable");
});
