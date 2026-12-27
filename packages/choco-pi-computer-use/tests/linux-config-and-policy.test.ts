import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { after, test } from "node:test";
import { appBlockFor, effectiveAppBlocklist, LINUX_HELPER_APP_ID } from "../src/app-policy.ts";
import {
  LINUX_SESSION_MODE_ENV,
  loadComputerUseConfig,
  VIRTUAL_COMPOSITOR_ENV,
  WAYLAND_VIRTUAL_INPUT_ENV,
} from "../src/config.ts";
import {
  GNOME_EXTENSION_UUID,
  linuxDesktopEntryPath,
  linuxGnomeExtensionDir,
  linuxHelperSocketPath,
  linuxPortalTokenPath,
} from "../src/platform/linux/helper-path.ts";
import { linuxHelperSourceHash } from "../src/platform/linux/helper-source.ts";

const scratch = await mkdtemp(path.join(os.tmpdir(), "cu-linux-m0-"));

after(async () => {
  await rm(scratch, { recursive: true, force: true });
});

test("Linux config defaults and overrides parse wayland_virtual_input, linux_session_mode, and virtual_compositor", async () => {
  const agentDir = path.join(scratch, "agent");
  const projectDir = path.join(scratch, "project");
  await mkdir(path.join(agentDir, "extensions"), { recursive: true });
  await mkdir(path.join(projectDir, ".pi"), { recursive: true });
  const saved = {
    agent: process.env.PI_CODING_AGENT_DIR,
    virt: process.env[WAYLAND_VIRTUAL_INPUT_ENV],
    mode: process.env[LINUX_SESSION_MODE_ENV],
    comp: process.env[VIRTUAL_COMPOSITOR_ENV],
  };
  try {
    process.env.PI_CODING_AGENT_DIR = agentDir;
    delete process.env[WAYLAND_VIRTUAL_INPUT_ENV];
    delete process.env[LINUX_SESSION_MODE_ENV];
    delete process.env[VIRTUAL_COMPOSITOR_ENV];

    const defaults = await loadComputerUseConfig(projectDir);
    assert.equal(defaults.config.wayland_virtual_input, "off");
    assert.equal(defaults.config.linux_session_mode, "live");
    assert.equal(defaults.config.virtual_compositor, "auto");

    await writeFile(
      path.join(agentDir, "extensions", "pi-computer-use.json"),
      JSON.stringify({
        wayland_virtual_input: "opt_in",
        linux_session_mode: "virtual_compositor",
        virtual_compositor: "kwin",
      }),
    );
    const fromFile = await loadComputerUseConfig(projectDir);
    assert.equal(fromFile.config.wayland_virtual_input, "opt_in");
    assert.equal(fromFile.config.linux_session_mode, "virtual_compositor");
    assert.equal(fromFile.config.virtual_compositor, "kwin");

    process.env[WAYLAND_VIRTUAL_INPUT_ENV] = "off";
    process.env[LINUX_SESSION_MODE_ENV] = "virtual_output";
    process.env[VIRTUAL_COMPOSITOR_ENV] = "mutter";
    const fromEnv = await loadComputerUseConfig(projectDir);
    assert.equal(fromEnv.config.wayland_virtual_input, "off");
    assert.equal(fromEnv.config.linux_session_mode, "virtual_output");
    assert.equal(fromEnv.config.virtual_compositor, "mutter");
  } finally {
    if (saved.agent === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = saved.agent;
    if (saved.virt === undefined) delete process.env[WAYLAND_VIRTUAL_INPUT_ENV];
    else process.env[WAYLAND_VIRTUAL_INPUT_ENV] = saved.virt;
    if (saved.mode === undefined) delete process.env[LINUX_SESSION_MODE_ENV];
    else process.env[LINUX_SESSION_MODE_ENV] = saved.mode;
    if (saved.comp === undefined) delete process.env[VIRTUAL_COMPOSITOR_ENV];
    else process.env[VIRTUAL_COMPOSITOR_ENV] = saved.comp;
  }
});

test("Linux app policy blocks helper app id, terminals, password managers, and polkit/pinentry dialogs", () => {
  assert.equal(appBlockFor({ bundleId: LINUX_HELPER_APP_ID, pid: 999_100 })?.reason, "helper");
  assert.equal(appBlockFor({ bundleId: "org.kde.konsole", pid: 999_101 })?.reason, "terminal");
  assert.equal(appBlockFor({ bundleId: "org.gnome.Ptyxis", pid: 999_102 })?.reason, "terminal");
  assert.equal(
    appBlockFor({ bundleId: "org.keepassxc.KeePassXC", pid: 999_103 })?.reason,
    "password_manager",
  );
  assert.equal(
    appBlockFor({ bundleId: "polkit-kde-authentication-agent-1", pid: 999_104 })?.reason,
    "system_authentication",
  );
  assert.equal(
    appBlockFor({ bundleId: "pinentry-gnome3", pid: 999_105 })?.reason,
    "system_authentication",
  );
  const blocklist = effectiveAppBlocklist();
  assert.ok(blocklist.bundleIds.includes(LINUX_HELPER_APP_ID));
  assert.ok(blocklist.bundleIds.includes("org.kde.konsole"));
  assert.ok(blocklist.bundleIds.includes("polkit-gnome-authentication-agent-1"));
});

test("Linux helper paths follow XDG base directories and overrides", () => {
  const env = {
    XDG_RUNTIME_DIR: "/run/user/1000",
    XDG_STATE_HOME: "/home/u/.state",
    XDG_DATA_HOME: "/home/u/.data",
  };
  assert.equal(
    linuxHelperSocketPath(env, "/home/u"),
    "/run/user/1000/choco-pi-computer-use/bridge.sock",
  );
  assert.equal(
    linuxHelperSocketPath({ ...env, PI_CU_SOCKET_PATH: "/tmp/custom.sock" }, "/home/u"),
    "/tmp/custom.sock",
  );
  assert.equal(
    linuxPortalTokenPath(env, "/home/u"),
    "/home/u/.state/choco-pi/computer-use-portal-token.json",
  );
  assert.equal(
    linuxDesktopEntryPath(env, "/home/u"),
    `/home/u/.data/applications/${LINUX_HELPER_APP_ID}.desktop`,
  );
  assert.equal(
    linuxGnomeExtensionDir(env, "/home/u"),
    `/home/u/.data/gnome-shell/extensions/${GNOME_EXTENSION_UUID}`,
  );
});

test("linuxHelperSourceHash is deterministic and changes when Rust sources or arch change", async () => {
  const pkgRoot = path.join(scratch, "fake-pkg");
  await mkdir(path.join(pkgRoot, "native", "linux", "src"), { recursive: true });
  await mkdir(path.join(pkgRoot, "native", "linux", "assets", "gnome-extension"), {
    recursive: true,
  });
  await writeFile(path.join(pkgRoot, "native", "linux", "Cargo.toml"), '[package]\nname="x"\n');
  await writeFile(path.join(pkgRoot, "native", "linux", "src", "main.rs"), "fn main() {}\n");
  await writeFile(
    path.join(pkgRoot, "native", "linux", "assets", "gnome-extension", "extension.gjs"),
    "export default class {}\n",
  );
  const x64a = await linuxHelperSourceHash("x64", pkgRoot);
  const x64b = await linuxHelperSourceHash("x64", pkgRoot);
  const arm64 = await linuxHelperSourceHash("arm64", pkgRoot);
  assert.equal(x64a, x64b);
  assert.notEqual(x64a, arm64);
  await writeFile(path.join(pkgRoot, "native", "linux", "src", "main.rs"), "fn main() { 1; }\n");
  const x64c = await linuxHelperSourceHash("x64", pkgRoot);
  assert.notEqual(x64a, x64c);
});
