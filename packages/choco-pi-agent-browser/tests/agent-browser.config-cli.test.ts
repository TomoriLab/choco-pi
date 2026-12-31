import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { after, before, test } from "node:test";
import { fileURLToPath } from "node:url";
import type { SecretStore } from "@choco-pi/shared/keyring";
import {
  getAgentBrowserConfigPaths,
  loadAgentBrowserConfig,
  resolveWebSearchCredential,
} from "../extensions/agent-browser/lib/config.ts";
import { updateSearchCredential } from "../scripts/config.ts";

const CONFIG_SCRIPT = resolve(dirname(fileURLToPath(import.meta.url)), "../scripts/config.ts");
const PROJECT_CONFIG_SEGMENTS = [".pi", "config", "pi-agent-browser-native", "config.json"];

interface CliRun {
  code: number;
  stderr: string;
  stdout: string;
}

let workspace = "";

before(async () => {
  workspace = await mkdtemp(join(tmpdir(), "agent-browser-config-cli-"));
});

after(async () => {
  await rm(workspace, { force: true, recursive: true });
});

function runConfig(args: string[], stdin?: string): Promise<CliRun> {
  return new Promise((resolveRun) => {
    const child = execFile(
      process.execPath,
      [CONFIG_SCRIPT, ...args],
      {
        cwd: workspace,
        env: {
          CHOCO_PI_HOME: join(workspace, "home", ".choco-pi"),
          HOME: join(workspace, "home"),
          DBUS_SESSION_BUS_ADDRESS: "unix:path=" + join(workspace, "no-bus"),
          PATH: process.env.PATH ?? "",
        },
      },
      (error, stdout, stderr) => {
        const code =
          error && "code" in error && Number.isInteger(error.code) ? Number(error.code) : 0;
        resolveRun({ code: error ? code || 1 : 0, stderr, stdout });
      },
    );
    child.stdin?.end(stdin ?? "");
  });
}

function projectConfigPath(): string {
  return join(workspace, ...PROJECT_CONFIG_SEGMENTS);
}

async function readProjectConfig(): Promise<string> {
  return readFile(projectConfigPath(), "utf8");
}

test("config CLI prints source-run help", async () => {
  const run = await runConfig(["--help"]);
  assert.equal(run.code, 0);
  assert.match(run.stdout, /node scripts\/config\.ts web-search set-key --stdin/);
  assert.doesNotMatch(run.stdout, /npm exec/);
});

test("config CLI rejects unknown options with usage exit code 2", async () => {
  const run = await runConfig(["paths", "--bogus"]);
  assert.equal(run.code, 2);
  assert.match(run.stderr, /Unknown option: --bogus/);
});

test("config CLI mutates project config while preserving unknown keys", async () => {
  await mkdir(dirname(projectConfigPath()), { recursive: true });
  await writeFile(projectConfigPath(), JSON.stringify({ custom: { kept: true } }));

  const setEnv = await runConfig(["web-search", "set-env", "EXA_API_KEY", "--project"]);
  assert.equal(setEnv.code, 0, setEnv.stderr);
  if (process.platform === "linux") {
    const before = await readProjectConfig();
    const unavailable = await runConfig(
      ["web-search", "set-key", "--stdin", "--provider", "brave", "--project"],
      "secret-value\n",
    );
    assert.notEqual(unavailable.code, 0);
    assert.match(unavailable.stderr, /keyring/);
    assert.doesNotMatch(unavailable.stdout + unavailable.stderr, /secret-value/);
    assert.equal(await readProjectConfig(), before);
  }
  const setKey =
    process.platform === "linux"
      ? await runConfig([
          "web-search",
          "set-command",
          "pass search-brave",
          "--provider",
          "brave",
          "--project",
        ])
      : await runConfig(
          ["web-search", "set-key", "--stdin", "--provider", "brave", "--project"],
          "secret-value\n",
        );
  assert.equal(setKey.code, 0, setKey.stderr);
  assert.doesNotMatch(setKey.stdout, /secret-value|pass search-brave/);
  const prefer = await runConfig(["web-search", "prefer", "brave", "--project"]);
  assert.equal(prefer.code, 0, prefer.stderr);
  const profile = await runConfig([
    "browser",
    "profile",
    "set",
    "Work",
    "--policy",
    "always",
    "--project",
  ]);
  assert.equal(profile.code, 0, profile.stderr);

  assert.deepEqual(JSON.parse(await readProjectConfig()), {
    version: 1,
    custom: { kept: true },
    webSearch: {
      exaApiKey: "$EXA_API_KEY",
      braveApiKey: process.platform === "linux" ? "!pass search-brave" : "secret-value",
      preferredProvider: "brave",
    },
    browser: { defaultProfile: { name: "Work", policy: "always" } },
  });
  if (process.platform !== "win32") {
    assert.equal((await stat(projectConfigPath())).mode & 0o777, 0o600);
  }

  const show = await runConfig(["show"]);
  assert.equal(show.code, 0, show.stderr);
  assert.match(show.stdout, /project: .*config\.json \[exists\]/);
  assert.doesNotMatch(show.stdout, /secret-value|pass search-brave/);

  const clear = await runConfig(["web-search", "clear", "--provider", "all", "--project"]);
  assert.equal(clear.code, 0, clear.stderr);
  const auto = await runConfig(["web-search", "prefer", "auto", "--project"]);
  assert.equal(auto.code, 0, auto.stderr);
  const clearProfile = await runConfig(["browser", "profile", "clear", "--project"]);
  assert.equal(clearProfile.code, 0, clearProfile.stderr);
  assert.deepEqual(JSON.parse(await readProjectConfig()), {
    version: 1,
    custom: { kept: true },
    webSearch: {},
    browser: {},
  });
});

function simulatedKeyring() {
  const items = new Map<string, string>();
  const keyring = (scope: string): SecretStore => ({
    read(id) {
      const value = items.get(scope + id);
      if (!value) return Promise.reject(new Error("No such item"));
      return Promise.resolve(value);
    },
    write(id, value) {
      items.set(scope + id, value);
      return Promise.resolve();
    },
    remove(id) {
      items.delete(scope + id);
      return Promise.resolve();
    },
  });
  return { keyring, items };
}

test(
  "search keys resolve through a symlinked workspace without following project config links",
  { skip: process.platform !== "linux" },
  async () => {
    const actual = join(workspace, "physical");
    const linked = join(workspace, "logical");
    await mkdir(join(actual, "project"), { recursive: true });
    await symlink(actual, linked);
    const cwd = join(linked, "project");
    const env = { HOME: join(workspace, "workspace-home") };
    const path = getAgentBrowserConfigPaths({ cwd, env }).project;
    const { keyring } = simulatedKeyring();
    await updateSearchCredential(
      { path, scope: "project" },
      { kind: "key", provider: "brave", value: "fixture-linked" },
      keyring,
    );
    for (const root of [cwd, join(actual, "project")]) {
      const state = await loadAgentBrowserConfig({ cwd: root, env });
      assert.equal(
        (await resolveWebSearchCredential(state, "brave", { keyring }))?.value,
        "fixture-linked",
      );
    }
  },
);

test(
  "a failed cleanup preserves a committed rotation and retries on the next credential change",
  { skip: process.platform !== "linux" },
  async () => {
    const cwd = join(workspace, "retire-keys");
    const env = { HOME: join(workspace, "retire-home") };
    const target = {
      path: getAgentBrowserConfigPaths({ cwd, env }).project,
      scope: "project" as const,
    };
    const { keyring, items } = simulatedKeyring();
    const locked = (scope: string): SecretStore => ({
      ...keyring(scope),
      remove: () => Promise.reject(new Error("Locked keyring")),
    });
    await updateSearchCredential(
      target,
      { kind: "key", provider: "exa", value: "fixture-old" },
      keyring,
    );
    await updateSearchCredential(
      target,
      { kind: "key", provider: "exa", value: "fixture-new" },
      locked,
    );
    const state = await loadAgentBrowserConfig({ cwd, env });
    assert.equal(
      (await resolveWebSearchCredential(state, "exa", { keyring }))?.value,
      "fixture-new",
    );
    await updateSearchCredential(target, { kind: "clear", provider: "exa" }, locked);
    await updateSearchCredential(target, { kind: "clear", provider: "exa" }, keyring);
    assert.equal(items.size, 0);
  },
);

test(
  "search keys stay in the Linux keyring across rotation, resolution and removal",
  { skip: process.platform !== "linux" },
  async () => {
    const cwd = join(workspace, "keys");
    const env = { HOME: join(workspace, "home"), BRAVE_API_KEY: "environment" };
    const target = {
      path: getAgentBrowserConfigPaths({ cwd, env }).project,
      scope: "project" as const,
    };
    const { keyring, items } = simulatedKeyring();
    for (const value of ["fixture-first", "fixture-second"]) {
      await updateSearchCredential(target, { kind: "key", provider: "brave", value }, keyring);
      const config = await readFile(target.path, "utf8");
      assert.match(config, /"braveApiKey": "keyring:[0-9a-f-]{36}"/);
      assert.doesNotMatch(config, /fixture-/);
      assert.equal(items.size, 1);
      const state = await loadAgentBrowserConfig({ cwd, env });
      assert.equal((await resolveWebSearchCredential(state, "brave", { keyring }))?.value, value);
    }
    const failed = (scope: string): SecretStore => ({
      ...keyring(scope),
      write: () => Promise.reject(new Error("Locked keyring")),
    });
    const previous = await readFile(target.path, "utf8");
    await assert.rejects(
      updateSearchCredential(
        target,
        { kind: "key", provider: "brave", value: "fixture-third" },
        failed,
      ),
      /Locked keyring/,
    );
    assert.equal(await readFile(target.path, "utf8"), previous);
    await updateSearchCredential(
      target,
      { kind: "source", provider: "brave", value: "$BRAVE_API_KEY" },
      keyring,
    );
    assert.equal(items.size, 0);
    const state = await loadAgentBrowserConfig({ cwd, env });
    assert.equal(
      (await resolveWebSearchCredential(state, "brave", { env, keyring }))?.value,
      "environment",
    );
    await updateSearchCredential(
      target,
      { kind: "key", provider: "exa", value: "fixture-exa" },
      keyring,
    );
    await updateSearchCredential(target, { kind: "clear", provider: "all" }, keyring);
    assert.equal(items.size, 0);
  },
);

test(
  "an intervening config edit survives a keyring write and the unpublished key is removed",
  { skip: process.platform !== "linux" },
  async () => {
    const cwd = join(workspace, "concurrent-edit");
    const path = getAgentBrowserConfigPaths({ cwd }).project;
    const { keyring, items } = simulatedKeyring();
    const edit = JSON.stringify({ webSearch: { enabled: false } });
    const concurrent = (scope: string): SecretStore => {
      const store = keyring(scope);
      return {
        ...store,
        async write(id, value) {
          await store.write(id, value);
          await writeFile(path, edit);
        },
      };
    };
    await assert.rejects(
      updateSearchCredential(
        { path, scope: "project" },
        { kind: "key", provider: "exa", value: "fixture-exa" },
        concurrent,
      ),
      /changed during keyring update/,
    );
    assert.equal(await readFile(path, "utf8"), edit);
    assert.equal(items.size, 0);
  },
);

test(
  "project references cannot retrieve another layer's or provider's search key",
  { skip: process.platform !== "linux" },
  async () => {
    const cwd = join(workspace, "replay");
    const env = { HOME: join(workspace, "replay-home") };
    const paths = getAgentBrowserConfigPaths({ cwd, env });
    const { keyring } = simulatedKeyring();
    await updateSearchCredential(
      { path: paths.global, scope: "global" },
      { kind: "key", provider: "exa", value: "fixture-exa" },
      keyring,
    );
    const config = await readFile(paths.global, "utf8");
    await mkdir(dirname(paths.project), { recursive: true });
    await writeFile(paths.project, config);
    const project = await loadAgentBrowserConfig({ cwd, env });
    await assert.rejects(resolveWebSearchCredential(project, "exa", { keyring }), /No such item/);
    await writeFile(paths.global, config.replace("exaApiKey", "braveApiKey"));
    const global = await loadAgentBrowserConfig({ cwd, env });
    await assert.rejects(resolveWebSearchCredential(global, "brave", { keyring }), /No such item/);
    const linked = join(workspace, "linked");
    await mkdir(linked);
    await symlink(join(env.HOME, ".pi"), join(linked, ".pi"));
    const redirected = await loadAgentBrowserConfig({ cwd: linked, env });
    await assert.rejects(
      resolveWebSearchCredential(redirected, "brave", { keyring }),
      /redirected path/,
    );
  },
);

test("config CLI validates provider and policy arguments", async () => {
  const provider = await runConfig(["web-search", "set-command", "pass", "--provider", "nope"]);
  assert.equal(provider.code, 2);
  assert.match(provider.stderr, /--provider must be one of exa, brave\./);
  const policy = await runConfig(["browser", "profile", "set", "Work", "--policy", "sometimes"]);
  assert.equal(policy.code, 2);
  assert.match(policy.stderr, /Invalid --policy value\./);
});
