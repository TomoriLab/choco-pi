import assert from "node:assert/strict";
import { execFile as execFileCallback } from "node:child_process";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { isJsonObject } from "../src/json.ts";
import {
  GNOME_EXTENSION_UUID,
  LINUX_HELPER_APP_ID,
  linuxDesktopEntryPath,
  linuxGnomeExtensionDir,
  linuxHelperPath,
  linuxHelperSocketPath,
  linuxHelperSourceHashPath,
  linuxPortalTokenPath,
} from "../src/platform/linux/helper-path.ts";
import { linuxHelperSourceHash } from "../src/platform/linux/helper-source.ts";

const execFile = promisify(execFileCallback);
const packageRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const setupScript = path.join(packageRoot, "scripts", "setup-helper.ts");

test("linux helper paths honor standalone, XDG, and explicit overrides", () => {
  const home = "/home/tester";
  const env = {
    CHOCO_PI_STANDALONE: "1",
    CHOCO_PI_HOME: "/opt/choco",
    XDG_RUNTIME_DIR: "/run/user/1000",
    XDG_STATE_HOME: "/state",
    XDG_DATA_HOME: "/data",
  };

  assert.equal(
    linuxHelperPath(env, home),
    path.join("/opt/choco", "agent", "helpers", "pi-computer-use", "linux-bridge"),
  );
  assert.equal(
    linuxHelperSourceHashPath(env, home),
    path.join("/opt/choco", "agent", "helpers", "pi-computer-use", "source.sha256"),
  );
  assert.equal(
    linuxHelperSocketPath(env),
    path.join("/run/user/1000", "choco-pi-computer-use", "bridge.sock"),
  );
  assert.equal(
    linuxPortalTokenPath(env, home),
    path.join("/state", "choco-pi", "computer-use-portal-token.json"),
  );
  assert.equal(
    linuxDesktopEntryPath(env, home),
    path.join("/data", "applications", `${LINUX_HELPER_APP_ID}.desktop`),
  );
  assert.equal(
    linuxGnomeExtensionDir(env, home),
    path.join("/data", "gnome-shell", "extensions", GNOME_EXTENSION_UUID),
  );
  assert.equal(
    linuxHelperSocketPath({ ...env, PI_CU_SOCKET_PATH: "/custom/bridge.sock" }),
    "/custom/bridge.sock",
  );
});

test("linuxHelperSourceHash is deterministic and distinguishes architectures", async () => {
  const x64First = await linuxHelperSourceHash("x64", packageRoot);
  const x64Second = await linuxHelperSourceHash("x64", packageRoot);
  const arm64 = await linuxHelperSourceHash("arm64", packageRoot);

  assert.match(x64First, /^[0-9a-f]{64}$/);
  assert.equal(x64First, x64Second);
  assert.notEqual(x64First, arm64);
});

test("setup-helper.ts validates Linux CLI flags and manages GNOME extension in isolated XDG_DATA_HOME", async () => {
  if (process.platform !== "linux") return;

  await assert.rejects(
    execFile(process.execPath, [setupScript, "--platform", "linux", "--build-only"]),
    /--build-only requires --out/,
  );

  await assert.rejects(
    execFile(process.execPath, [setupScript, "--platform", "linux", "--out", "/tmp/unused"]),
    /--out is only valid with --build-only/,
  );

  const otherArch = process.arch === "x64" ? "arm64" : "x64";
  await assert.rejects(
    execFile(process.execPath, [
      setupScript,
      "--platform",
      "linux",
      "--arch",
      otherArch,
      "--build-only",
      "--out",
      "/tmp/unused",
    ]),
    /Cross-compiling the Linux helper/,
  );

  const tempDir = await fs.mkdtemp(path.join(os.tmpdir(), "choco-pi-gnome-ext-test-"));
  try {
    const env = { ...process.env, XDG_DATA_HOME: tempDir };
    await execFile(
      process.execPath,
      [setupScript, "--platform", "linux", "--install-gnome-extension"],
      { env },
    );

    const extDir = path.join(tempDir, "gnome-shell", "extensions", GNOME_EXTENSION_UUID);
    const [extJs, metaRaw] = await Promise.all([
      fs.readFile(path.join(extDir, "extension.js"), "utf8"),
      fs.readFile(path.join(extDir, "metadata.json"), "utf8"),
    ]);
    assert.match(extJs, /dev\.choco_pi\.ComputerUse1/);
    const meta: unknown = JSON.parse(metaRaw);
    assert.ok(isJsonObject(meta));
    assert.equal(meta.uuid, GNOME_EXTENSION_UUID);

    await execFile(
      process.execPath,
      [setupScript, "--platform", "linux", "--uninstall-gnome-extension"],
      { env },
    );
    await assert.rejects(fs.access(extDir));
  } finally {
    await fs.rm(tempDir, { recursive: true, force: true });
  }
});
