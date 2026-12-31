import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import type { SecretStore } from "@choco-pi/shared/keyring";
import { FileAuthStorageBackend } from "../scripts/keyring/pi-compat.ts";
import { McpOAuthCredentialStore } from "../node_modules/@earendil-works/pi-coding-agent/dist/extensions/mcp/oauth.js";
import { installMcpKeyring } from "../scripts/keyring/mcp.ts";

const serverUrl = "https://mcp.example.invalid/";
const state = {
  serverUrl,
  tokens: {
    access_token: "synthetic-access",
    token_type: "Bearer",
    refresh_token: "synthetic-refresh",
  },
  codeVerifier: "synthetic-verifier",
};
const legacy = JSON.stringify({ [serverUrl]: state });

async function fixture(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "choco-pi-mcp-keyring-"));
  const file = join(dir, "mcp-auth.json");
  const previous = process.env.PI_CODING_AGENT_DIR;
  const prototype = FileAuthStorageBackend.prototype;
  const descriptors = Object.getOwnPropertyDescriptors(prototype);
  process.env.PI_CODING_AGENT_DIR = dir;
  t.mock.method(process, "cwd", () => join(dir, "project"));
  t.after(async () => {
    Object.defineProperty(prototype, "withLock", descriptors.withLock);
    Object.defineProperty(prototype, "withLockAsync", descriptors.withLockAsync);
    if (previous === undefined) delete process.env.PI_CODING_AGENT_DIR;
    else process.env.PI_CODING_AGENT_DIR = previous;
    await rm(dir, { recursive: true, force: true });
  });

  const keys = new Map<string, string>();
  const store: SecretStore = {
    read(id) {
      const value = keys.get(id);
      if (value === undefined) return Promise.reject(new Error("Keyring locked"));
      return Promise.resolve(value);
    },
    write(id, value) {
      keys.set(id, value);
      return Promise.resolve();
    },
    remove(id) {
      keys.delete(id);
      return Promise.resolve();
    },
  };
  const install = (args: string[] = []) => installMcpKeyring(dir, () => store, args);
  return { dir, file, keys, store, install };
}

test("Pi migrates MCP state and persists sign-in, refresh and logout without plaintext", async (t) => {
  const { file, keys, install } = await fixture(t);
  await writeFile(file, legacy);
  await install();
  const encrypted = await readFile(file, "utf8");
  assert.doesNotMatch(encrypted, /synthetic|example\.invalid/);
  assert.equal(keys.size, 1);
  for (const value of keys.values()) assert.ok(!encrypted.includes(value));
  const server = new McpOAuthCredentialStore().forServer("test", serverUrl);
  assert.deepEqual(await server.load(), state);
  const refreshed = { ...state.tokens, access_token: "synthetic-rotated" };
  await server.save({ ...state, tokens: refreshed });
  const changed = await readFile(file, "utf8");
  assert.notEqual(changed, encrypted);
  assert.doesNotMatch(changed, /synthetic|example\.invalid/);
  await install();
  const restored = new McpOAuthCredentialStore();
  assert.deepEqual(restored.tokens("test", serverUrl), refreshed);
  assert.equal(restored.remove("test", serverUrl), true);
  assert.equal(await restored.forServer("test", serverUrl).load(), undefined);
  assert.equal(keys.size, 1);
});

test("MCP rejects damaged ciphertext and missing keys without overwriting credentials", async (t) => {
  const { dir, file, keys, install } = await fixture(t);
  await writeFile(
    join(dir, "mcp.json"),
    JSON.stringify({ mcpServers: { test: { url: serverUrl } } }),
  );
  await install();
  const server = new McpOAuthCredentialStore().forServer("test", serverUrl);
  await server.save(state);
  const encrypted = await readFile(file, "utf8");
  const damaged = encrypted.replace(
    /("payload":")(.{1})/u,
    (_match, prefix: string, char: string) => prefix + (char === "A" ? "B" : "A"),
  );
  await writeFile(file, damaged);
  await assert.rejects(async () => {
    await server.save(state);
  }, /Cannot verify/);
  assert.equal(await readFile(file, "utf8"), damaged);
  await writeFile(file, encrypted);
  keys.clear();
  await assert.rejects(install(), /Keyring locked/);
  assert.equal(await readFile(file, "utf8"), encrypted);
});

test("MCP migration preserves plaintext on keyring failure and rejects linked auth files", async (t) => {
  const { dir, file, install, store } = await fixture(t);
  await writeFile(file, legacy);
  store.write = () => Promise.reject(new Error("Keyring locked"));
  await assert.rejects(install(), /Keyring locked/);
  assert.equal(await readFile(file, "utf8"), legacy);
  const linked = join(dir, "linked");
  await writeFile(linked, legacy);
  await rm(file);
  await symlink(linked, file);
  await assert.rejects(install(), /Cannot verify/);
  assert.equal(await readFile(linked, "utf8"), legacy);
});

test("an unconfigured profile cannot save MCP OAuth in plaintext or affect other stores", async (t) => {
  const { dir, file, install, keys } = await fixture(t);
  await install();
  const server = new McpOAuthCredentialStore().forServer("test", serverUrl);
  await assert.rejects(async () => {
    await server.load();
  }, /restart/iu);
  await assert.rejects(async () => {
    await server.save(state);
  }, /mcp login/);
  await assert.rejects(readFile(file), { code: "ENOENT" });
  assert.equal(keys.size, 0);
  for (const name of ["auth.json", "models-store.json"]) {
    const path = join(dir, name);
    const backend = new FileAuthStorageBackend(path);
    backend.withLock(() => ({ result: undefined, next: "{}\n" }));
    const current = await backend.withLockAsync((value) => Promise.resolve({ result: value }));
    assert.equal(current, "{}\n");
    assert.equal(await readFile(path, "utf8"), "{}\n");
  }
});

test("competing initializers adopt the published key and discard the unused one", async (t) => {
  const { file, keys, install, store } = await fixture(t);
  await writeFile(file, legacy);
  const firstWrite = Promise.withResolvers<void>();
  const finishFirst = Promise.withResolvers<void>();
  store.write = async (id, value) => {
    keys.set(id, value);
    if (keys.size !== 1) return;
    firstWrite.resolve();
    await finishFirst.promise;
  };
  const first = install();
  await firstWrite.promise;
  try {
    await install();
  } finally {
    finishFirst.resolve();
  }
  await first;
  assert.equal(keys.size, 1);
  assert.deepEqual(new McpOAuthCredentialStore().tokens("test", serverUrl), state.tokens);
  assert.doesNotMatch(await readFile(file, "utf8"), /synthetic/);
});

test("MCP validates the current file after unlocking the system keyring", async (t) => {
  const { file, keys, install, store } = await fixture(t);
  await writeFile(file, legacy);
  await install();
  const replacement = JSON.stringify({ [serverUrl]: { ...state, codeVerifier: "replacement" } });
  store.read = async (id) => {
    const key = keys.get(id);
    assert.ok(key);
    await writeFile(file, replacement);
    return key;
  };
  await assert.rejects(install(), /Cannot verify/);
  assert.equal(await readFile(file, "utf8"), replacement);
  assert.equal(keys.size, 1);
});

test("disabled MCP, provider commands and metadata queries do not unlock MCP credentials", async (t) => {
  const { file, install, store } = await fixture(t);
  await writeFile(file, legacy);
  store.write = () => Promise.reject(new Error("Keyring locked"));
  for (const args of [
    ["--offline", "--no-mcp"],
    ["auth", "login"],
    ["--offline", "auth", "check"],
    ["--agent-dir", "/ignored", "--offline", "auth", "logout"],
    ["--agent-dir", "/ignored", "--no-mcp"],
    ["--provider", "test", "--list-models"],
    ["mcp", "add", "tool", "--", "tool"],
    ["--help"],
  ]) {
    await install(args);
  }
  assert.equal(await readFile(file, "utf8"), legacy);
  await assert.rejects(install(["--", "--no-mcp"]), /Keyring locked/);
  await assert.rejects(install(["--name", "--no-mcp"]), /Keyring locked/);
});

test("global MCP settings without an active OAuth server do not require a keyring", async (t) => {
  const { dir, file, install, store } = await fixture(t);
  store.write = () => Promise.reject(new Error("Keyring locked"));
  for (const contents of [
    "",
    "{}",
    '{"mcpServers":{}}',
    JSON.stringify({
      mcpServers: {
        stdio: { command: "tool" },
        disabled: { url: serverUrl, enabled: false },
        delegated: { url: serverUrl, auth: { provider: "example" } },
        header: { url: serverUrl, headers: { AUTHORIZATION: "$EXAMPLE" } },
      },
    }),
  ]) {
    await writeFile(join(dir, "mcp.json"), contents);
    await install();
  }
  await assert.rejects(readFile(file), { code: "ENOENT" });
  await assert.rejects(install(["--offline", "mcp", "login", "test"]), /Keyring locked/);
});

test("project-only MCP can persist credentials without the launcher parsing project settings", async (t) => {
  const { dir, file, install } = await fixture(t);
  const project = join(dir, "project");
  await mkdir(join(project, ".pi"), { recursive: true });
  const settings = join(project, ".pi", "mcp.json");
  await writeFile(settings, "unparsed project settings");
  await install();
  await new McpOAuthCredentialStore().forServer("test", serverUrl).save(state);
  assert.doesNotMatch(await readFile(file, "utf8"), /synthetic/);
  assert.equal(await readFile(settings, "utf8"), "unparsed project settings");
});

test("a session without a key reports credentials created by another process", async (t) => {
  const { file, install } = await fixture(t);
  await install();
  const store = new McpOAuthCredentialStore();
  await writeFile(file, legacy);
  assert.throws(() => store.tokens("test", serverUrl), /restart/iu);
  assert.equal(await readFile(file, "utf8"), legacy);
});

test("an unexpected async SDK write refuses to save MCP plaintext", async (t) => {
  const { file, install } = await fixture(t);
  await install();
  const backend = new FileAuthStorageBackend(file);
  await assert.rejects(
    backend.withLockAsync(() => Promise.resolve({ result: undefined, next: legacy })),
    /Unsupported Pi MCP/,
  );
  await assert.rejects(readFile(file), { code: "ENOENT" });
});
