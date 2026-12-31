import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdtemp, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import { promisify } from "node:util";
import { KeyringAuth } from "@choco-pi/shared/keyring-auth";
import { MissingKeyringItem, type SecretStore } from "@choco-pi/shared/keyring";
import { ProviderCredentials } from "../scripts/keyring/providers.ts";

const initial = {
  anthropic: { type: "api_key", key: "$TEST_ACCOUNT", env: { TEST_ACCOUNT: "test-secret" } },
  "openai-codex": {
    type: "oauth",
    refresh: "test-refresh",
    access: "test-access",
    expires: 3,
    extra: "test-field",
  },
  figma: { token: "test-token" },
};
const original = JSON.stringify(initial);

async function fixture(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "keyring-provider-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const file = join(dir, "auth.json");
  const data = new Map<string, string>();
  let writes = 0;
  const state = { locked: false, failAt: -1 };
  function store(scope: string): SecretStore {
    return {
      read(id) {
        const value = data.get(scope + id);
        if (state.locked) return Promise.reject(new Error("unavailable"));
        if (value === undefined) return Promise.reject(new MissingKeyringItem());
        return Promise.resolve(value);
      },
      write(id, value) {
        if (state.locked || ++writes === state.failAt)
          return Promise.reject(new Error("unavailable"));
        data.set(scope + id, value);
        return Promise.resolve();
      },
      remove(id) {
        if (state.locked) return Promise.reject(new Error("unavailable"));
        data.delete(scope + id);
        return Promise.resolve();
      },
    };
  }
  const auth = new KeyringAuth(file, store);
  const credentials = new ProviderCredentials(auth);
  await writeFile(file, original, { mode: 0o600 });
  return { dir, file, data, state, store, auth, credentials };
}

test("migration keeps per-provider metadata and resolves both API and full OAuth credentials", async (t) => {
  const { file, auth, credentials, data, state } = await fixture(t);
  await auth.migrate();
  const index = await readFile(file, "utf8");
  assert.doesNotMatch(index, /test-|TEST_ACCOUNT|refresh|expires|token/);
  assert.equal((await stat(file)).mode & 0o777, 0o600);
  assert.equal(data.size, 3);
  await auth.migrate();
  assert.equal(await readFile(file, "utf8"), index);
  assert.deepEqual(await auth.read("figma"), initial.figma);
  assert.deepEqual(await credentials.read("openai-codex"), initial["openai-codex"]);
  assert.deepEqual(await credentials.read("anthropic"), {
    ...initial.anthropic,
    key: "test-secret",
  });
  state.locked = true;
  assert.deepEqual(await credentials.list(), [
    { providerId: "anthropic", type: "api_key" },
    { providerId: "openai-codex", type: "oauth" },
  ]);
  await assert.rejects(credentials.read("anthropic"), /unavailable/);
  assert.equal(await credentials.read("other"), undefined);
});

test("failed migration and failed login leave no published partial credentials", async (t) => {
  const { file, auth, state, data, credentials } = await fixture(t);
  state.failAt = 2;
  await assert.rejects(auth.migrate(), /unavailable/);
  assert.equal(await readFile(file, "utf8"), original);
  assert.equal(data.size, 0);
  await auth.migrate();
  const before = await readFile(file, "utf8");
  state.locked = true;
  await assert.rejects(
    credentials.modify("new", () => Promise.resolve({ type: "api_key", key: "unpublished" })),
    /unavailable/,
  );
  assert.equal(await readFile(file, "utf8"), before);
  await credentials.delete("anthropic");
  assert.equal(await credentials.read("anthropic"), undefined);
  assert.equal(data.size, 3);
  const queue = file + ".keyring-cleanup.json";
  assert.doesNotMatch(await readFile(queue, "utf8"), /test-secret|unpublished/);
  state.locked = false;
  await auth.migrate();
  assert.equal(data.size, 2);
  await assert.rejects(readFile(queue), { code: "ENOENT" });
});

test("independent clients serialize refresh against the newest credential and logout removes it", async (t) => {
  const { auth, credentials, store, file, data } = await fixture(t);
  await auth.migrate();
  const second = new ProviderCredentials(new KeyringAuth(file, store));
  const name = "openai-codex";
  await Promise.all(
    [credentials, second].map((client) =>
      client.modify(name, (current) => {
        assert.ok(current?.type === "oauth");
        return Promise.resolve({ ...current, refresh: current.refresh + "-new" });
      }),
    ),
  );
  assert.deepEqual(await credentials.read(name), {
    ...initial[name],
    refresh: "test-refresh-new-new",
  });
  assert.equal(data.size, 3);
  await second.delete(name);
  assert.equal(data.size, 2);
  assert.equal(await credentials.read(name), undefined);
  assert.doesNotMatch(await readFile(file, "utf8"), /openai-codex|test-/);
});

test("malformed and linked auth files are never replaced or included in diagnostics", async (t) => {
  const { auth, file, dir, data } = await fixture(t);
  await writeFile(file, '{"test-private":bad}');
  await assert.rejects(auth.migrate(), {
    message: "Invalid credential data. The original was not modified.",
  });
  const target = join(dir, "target");
  await writeFile(target, original);
  await rm(file);
  await symlink(target, file);
  await assert.rejects(auth.migrate(), /without links/);
  assert.equal(await readFile(target, "utf8"), original);
  assert.equal(data.size, 0);
});

test(
  "the standalone Linux CLI cannot bypass a missing keyring during profile migration",
  { skip: process.platform !== "linux" },
  async (t) => {
    const { dir, file } = await fixture(t);
    const run = promisify(execFile);
    const env = {
      HOME: dir,
      PATH: process.env.PATH,
      PI_OFFLINE: "1",
      CHOCO_PI_HOME: dir,
      DBUS_SESSION_BUS_ADDRESS: "unix:path=" + join(dir, "no-bus"),
    };
    await run("bin/choco-pi", ["self", "setup"], { env });
    await assert.rejects(
      run(
        "bin/choco-pi",
        ["--agent-dir", dir, "auth", "check", "--provider", "anthropic", "--no-refresh", "--json"],
        { env },
      ),
      /System keyring request failed/,
    );
    assert.equal(await readFile(file, "utf8"), original);
  },
);

test("Pi's default model runtime signs in, reopens and signs out through the system store", async (t) => {
  const { dir, file, store, data } = await fixture(t);
  const { ModelRuntime } = await import("@earendil-works/pi-coding-agent");
  const { AuthStorage, ReadOnlyAuthStorage } =
    await import("../node_modules/@earendil-works/pi-coding-agent/dist/core/auth-storage.js");
  const { installProviderKeyring } = await import("../scripts/keyring/providers.ts");
  const handlers = Object.getOwnPropertyDescriptors(ReadOnlyAuthStorage.prototype);
  const factory = Object.getOwnPropertyDescriptors(AuthStorage).create;
  t.after(() => {
    Object.defineProperty(AuthStorage, "create", factory);
    Object.defineProperties(ReadOnlyAuthStorage.prototype, {
      read: handlers.read,
      list: handlers.list,
    });
  });
  await writeFile(file, "{}");
  await installProviderKeyring(dir, store);
  const opts = {
    authPath: file,
    modelsPath: null,
    allowModelNetwork: false,
    refreshOnCreate: false,
  };
  const runtime = await ModelRuntime.create(opts);
  t.after(() => runtime.dispose());
  await runtime.login("anthropic", "api_key", {
    prompt: () => Promise.resolve("synthetic-runtime-key"),
    notify: () => undefined,
  });
  assert.equal(data.size, 1);
  assert.doesNotMatch(await readFile(file, "utf8"), /synthetic-runtime-key/);
  const reopened = await ModelRuntime.create(opts);
  t.after(() => reopened.dispose());
  await assert.rejects(
    new ReadOnlyAuthStorage(join(dir, "other.json")).read("anthropic"),
    /Unexpected read-only credential profile/,
  );
  assert.equal((await reopened.getAuth("anthropic"))?.auth.apiKey, "synthetic-runtime-key");
  assert.deepEqual(await new ReadOnlyAuthStorage(file).read("anthropic"), {
    type: "api_key",
    key: "synthetic-runtime-key",
  });
  await reopened.logout("anthropic");
  assert.equal(data.size, 0);
  assert.deepEqual(await AuthStorage.create(file).list(), []);
});

test("Pi imports legacy credentials before an auth index exists and preserves unrelated settings", async (t) => {
  const { dir, auth, file, data, state } = await fixture(t);
  await rm(file);
  const oauth = join(dir, "oauth.json");
  const settings = join(dir, "settings.json");
  const old = JSON.stringify({
    legacy: { access: "fake-legacy", refresh: "fake-rotate", expires: 1 },
  });
  const keys = JSON.stringify({
    theme: "dark",
    apiKeys: { legacy: "duplicate", second: "fake-key" },
    chocoPi: { ui: { kept: true } },
  });
  await writeFile(oauth, old);
  await writeFile(settings, keys);
  state.locked = true;
  await assert.rejects(auth.migrate(), /unavailable/);
  await assert.rejects(readFile(file), { code: "ENOENT" });
  assert.equal(await readFile(oauth, "utf8"), old);
  assert.equal(await readFile(settings, "utf8"), keys);
  state.locked = false;
  await auth.migrate();
  assert.equal(data.size, 2);
  assert.equal((await auth.read("legacy"))?.access, "fake-legacy");
  assert.equal((await auth.read("second"))?.key, "fake-key");
  assert.doesNotMatch(await readFile(file, "utf8"), /fake-/);
  assert.deepEqual(JSON.parse(await readFile(settings, "utf8")), {
    theme: "dark",
    chocoPi: { ui: { kept: true } },
  });
  await assert.rejects(readFile(oauth), { code: "ENOENT" });
  await auth.delete("legacy");
  await auth.migrate();
  assert.equal(await auth.read("legacy"), undefined);
});

test("unavailable cleanup does not turn successful rotation into failure and is retried", async (t) => {
  const { file, auth, data, store } = await fixture(t);
  await auth.migrate();
  const locked = new KeyringAuth(file, (scope) => ({
    ...store(scope),
    remove: () => Promise.reject(new Error("locked")),
  }));
  const next = { type: "oauth", access: "updated", refresh: "rotated", expires: 5 };
  assert.deepEqual(await locked.modify("openai-codex", () => Promise.resolve(next)), next);
  assert.deepEqual(await auth.read("openai-codex"), next);
  assert.equal(data.size, 4);
  await auth.migrate();
  assert.equal(data.size, 3);
  assert.deepEqual(await auth.read("openai-codex"), next);
});

test("only a confirmed missing item permits relogin without the old value", async (t) => {
  const { auth, credentials, file, state, data } = await fixture(t);
  await auth.migrate();
  const before = await readFile(file, "utf8");
  const login = () =>
    credentials.modify("anthropic", () => Promise.resolve({ type: "api_key", key: "replacement" }));
  state.locked = true;
  await assert.rejects(login(), /unavailable/);
  assert.equal(await readFile(file, "utf8"), before);
  state.locked = false;
  data.clear();
  assert.equal(await credentials.read("anthropic"), undefined);
  await login();
  assert.deepEqual(await credentials.read("anthropic"), { type: "api_key", key: "replacement" });
  assert.doesNotMatch(await readFile(file, "utf8"), /replacement/);
});

test("a missing auth file stays absent until a credential is saved", async (t) => {
  const { auth, file } = await fixture(t);
  await rm(file);
  await auth.migrate();
  assert.deepEqual(await auth.list(), {});
  await assert.rejects(readFile(file), { code: "ENOENT" });
});

test("refuse incompatible Pi storage before touching credentials", async (t) => {
  const { checkPiStorage } = await import("../scripts/keyring/pi-compat.ts");
  const { file, dir, store } = await fixture(t);
  assert.throws(() => {
    checkPiStorage("2.0.0");
  }, /Unverified Pi/);
  const { installProviderKeyring } = await import("../scripts/keyring/providers.ts");
  const { ReadOnlyAuthStorage } = await import("../scripts/keyring/pi-compat.ts");
  const prototype = ReadOnlyAuthStorage.prototype;
  const descriptor = Object.getOwnPropertyDescriptors(prototype).read;
  try {
    Object.defineProperty(prototype, "read", { ...descriptor, writable: false });
    await assert.rejects(installProviderKeyring(dir, store), /Unsupported Pi/);
    assert.equal(await readFile(file, "utf8"), original);
  } finally {
    Object.defineProperty(prototype, "read", descriptor);
  }
});

test("a newer legacy value survives concurrent migration and a retry", async (t) => {
  const { dir, file, store } = await fixture(t);
  await rm(file);
  const source = join(dir, "oauth.json");
  const previous = JSON.stringify({ legacy: { access: "first", refresh: "old", expires: 1 } });
  const changed = JSON.stringify({ legacy: { access: "second", refresh: "new", expires: 2 } });
  await writeFile(source, previous);
  const auth = new KeyringAuth(file, (scope) => {
    const original = store(scope);
    return {
      ...original,
      async write(id, value) {
        await original.write(id, value);
        await writeFile(source, changed);
      },
    };
  });
  await assert.rejects(auth.migrate(), /changed/);
  assert.equal(await readFile(source, "utf8"), changed);
  await new KeyringAuth(file, store).migrate();
  assert.equal((await auth.read("legacy"))?.access, "second");
});

test("Pi's existing index takes precedence over stale legacy credentials after logout", async (t) => {
  const { dir, file, auth } = await fixture(t);
  await writeFile(file, "{}");
  const old = JSON.stringify({ legacy: { access: "stale", refresh: "old", expires: 1 } });
  await writeFile(join(dir, "oauth.json"), old);
  await auth.migrate();
  assert.equal(await auth.read("legacy"), undefined);
  assert.equal(await readFile(join(dir, "oauth.json"), "utf8"), old);
});

test("post-publish recovery will not delete changed legacy data or restore a stale login", async (t) => {
  const { auth, file, dir, data } = await fixture(t);
  await auth.migrate();
  const snapshot = await readFile(file, "utf8");
  const source = join(dir, "oauth.json");
  const marker = file + ".legacy-pending";
  await writeFile(marker, snapshot);
  const newer = JSON.stringify({
    "openai-codex": { access: "other", refresh: "changed", expires: 8 },
  });
  await writeFile(source, newer);
  await assert.rejects(auth.migrate(), /Source preserved/);
  assert.equal(await readFile(source, "utf8"), newer);
  assert.equal(await readFile(file, "utf8"), snapshot);
  await writeFile(source, JSON.stringify({ "openai-codex": initial["openai-codex"] }));
  await auth.migrate();
  assert.equal(data.size, 3);
  await assert.rejects(readFile(source), { code: "ENOENT" });
  await assert.rejects(readFile(marker), { code: "ENOENT" });
});

test(
  "a refresh callback can read the last committed credential without blocking on itself",
  { timeout: 3000 },
  async (t) => {
    const { auth } = await fixture(t);
    await auth.migrate();
    await auth.modify("openai-codex", async (value) => {
      assert.deepEqual(await auth.read("openai-codex"), value);
      assert.deepEqual(await auth.read("figma"), initial.figma);
      return undefined;
    });
  },
);
