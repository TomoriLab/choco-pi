import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import type { SecretStore } from "@choco-pi/shared/keyring";
import { jsonObjectOf, parseJsonValue } from "@choco-pi/shared/json";
import { isStringValue } from "../value-guards.ts";
import {
  migrateWebSearchKeys,
  readWebSearchKey,
  saveProtectedWebSearchSettings,
} from "../keyring.ts";
import {
  getCachedWebSearchConfig,
  loadWebSearchConfig,
  migrateLegacyWebSearchConfig,
  saveWebSearchConfig,
} from "../config-loader.ts";
import { resolveCredential } from "../credential-source.ts";
import { settle } from "./test-support.ts";

async function fixtureDir(t: TestContext): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "web-keyring-"));
  const original = process.env;
  process.env = {
    ...original,
    PI_CODING_AGENT_DIR: dir,
    CHOCO_PI_KEYRING: "1",
    DBUS_SESSION_BUS_ADDRESS: "unix:path=" + join(dir, "unavailable"),
  };
  t.after(async () => {
    process.env = original;
    await rm(dir, { recursive: true, force: true });
  });
  return dir;
}

test(
  "locked web search storage never writes a literal key or replaces the previous settings",
  { skip: process.platform !== "linux" },
  async (t) => {
    const dir = await fixtureDir(t);
    const file = join(dir, "settings.json");
    const previous = JSON.stringify({ theme: "dark" });
    await writeFile(file, previous);
    await assert.rejects(saveWebSearchConfig({ exaApiKey: "synthetic-new-value" }), /keyring/);
    assert.equal(await readFile(file, "utf8"), previous);
  },
);

function testStore() {
  const values = new Map<string, string>();
  const keyring = (scope: string): SecretStore => ({
    read: (id) =>
      settle(() => {
        const value = values.get(scope + id);
        assert.ok(value);
        return value;
      }),
    write: (id, value) =>
      settle(() => {
        values.set(scope + id, value);
      }),
    remove: (id) =>
      settle(() => {
        assert.ok(values.delete(scope + id));
      }),
  });
  return { keyring, values };
}

test(
  "web search retries interrupted key retirement without failing committed changes",
  { skip: process.platform !== "linux" },
  async (t) => {
    const dir = await fixtureDir(t);
    const { keyring, values } = testStore();
    const locked = (scope: string): SecretStore => ({
      ...keyring(scope),
      remove: () => Promise.reject(new Error("Locked keyring")),
    });
    await saveProtectedWebSearchSettings(dir, { exaApiKey: "fixture-old" }, keyring);
    const result = await saveProtectedWebSearchSettings(dir, { exaApiKey: "fixture-new" }, locked);
    assert.ok(isStringValue(result.exaApiKey));
    assert.equal(await readWebSearchKey(dir, "Exa", result.exaApiKey, keyring), "fixture-new");
    await loadWebSearchConfig({ fresh: true });
    assert.equal(getCachedWebSearchConfig().exaApiKey, result.exaApiKey);
    await saveWebSearchConfig({ exaApiKey: "$EXA_API_KEY" });
    assert.equal(getCachedWebSearchConfig().exaApiKey, "$EXA_API_KEY");
    await saveProtectedWebSearchSettings(dir, { exaApiKey: undefined }, keyring);
    assert.equal(values.size, 0);
  },
);

test(
  "legacy search keys migrate before archiving, stay scoped and rotate without resolving commands",
  { skip: process.platform !== "linux" },
  async (t) => {
    const dir = await fixtureDir(t);
    const legacy = join(dir, "web-search.json");
    const file = join(dir, "settings.json");
    const { keyring, values } = testStore();
    const keys = {
      openaiApiKey: "$OPENAI_TOKEN",
      exaApiKey: "synthetic-legacy",
      kagiApiKey: "!read-kagi",
      datalabApiKey: "synthetic-datalab",
      priority: ["kagi", "exa"],
    };
    await writeFile(legacy, JSON.stringify(keys));
    await migrateWebSearchKeys(dir, [legacy], keyring);
    assert.equal((await migrateLegacyWebSearchConfig()).kind, "migrated");
    assert.equal(values.size, 2);
    for (const path of [file, legacy + ".migrated"]) {
      const content = await readFile(path, "utf8");
      assert.doesNotMatch(content, /synthetic-/);
      assert.match(content, /keyring:/);
      assert.match(content, /!read-kagi/);
      assert.match(content, /\$OPENAI_TOKEN/);
    }
    const archived = jsonObjectOf(parseJsonValue(await readFile(legacy + ".migrated", "utf8")));
    assert.ok(archived && isStringValue(archived.exaApiKey));
    const reference = archived.exaApiKey;
    assert.equal(await readWebSearchKey(dir, "Exa", reference, keyring), "synthetic-legacy");
    await assert.rejects(readWebSearchKey(dir, "Kagi", reference, keyring));
    assert.equal(
      await resolveCredential({
        provider: "Exa",
        configuredValue: reference,
        environmentValue: "override",
      }),
      "override",
    );
    await assert.rejects(
      resolveCredential({ provider: "Exa", configuredValue: reference }),
      /keyring/i,
    );
    const updated = await saveProtectedWebSearchSettings(
      dir,
      { exaApiKey: "replacement", datalabApiKey: undefined },
      keyring,
    );
    assert.ok(isStringValue(updated.exaApiKey));
    assert.equal(await readWebSearchKey(dir, "Exa", updated.exaApiKey, keyring), "replacement");
    assert.equal(values.size, 1);
    assert.deepEqual(updated.priority, keys.priority);
    assert.doesNotMatch(await readFile(file, "utf8"), /replacement/);
  },
);

test(
  "migrating keys in existing settings preserves unrelated values and is idempotent",
  { skip: process.platform !== "linux" },
  async (t) => {
    const dir = await fixtureDir(t);
    const file = join(dir, "settings.json");
    const { keyring, values } = testStore();
    await writeFile(
      file,
      JSON.stringify({
        theme: "dark",
        chocoPi: {
          webSearch: {
            openaiApiKey: "synthetic-openai",
            kagiApiKey: "synthetic-kagi",
            priority: ["kagi"],
          },
        },
      }),
    );
    await migrateWebSearchKeys(dir, [], keyring);
    const stored = await readFile(file, "utf8");
    assert.match(stored, /dark/);
    assert.match(stored, /priority/);
    assert.doesNotMatch(stored, /synthetic/);
    await migrateWebSearchKeys(dir, [], keyring);
    assert.equal(await readFile(file, "utf8"), stored);
    assert.equal(values.size, 2);
  },
);

test(
  "a competing key update aborts migration and discards only the uncommitted keyring item",
  { skip: process.platform !== "linux" },
  async (t) => {
    const dir = await fixtureDir(t);
    const file = join(dir, "settings.json");
    const { keyring, values } = testStore();
    const replacement = JSON.stringify({ chocoPi: { webSearch: { exaApiKey: "$NEW_EXA_KEY" } } });
    await writeFile(
      file,
      JSON.stringify({ chocoPi: { webSearch: { exaApiKey: "old-test-key" } } }),
    );
    await assert.rejects(
      migrateWebSearchKeys(dir, [], (scope) => {
        const target = keyring(scope);
        return {
          ...target,
          async write(id, value) {
            await target.write(id, value);
            await writeFile(file, replacement);
          },
        };
      }),
      /changed during/,
    );
    assert.equal(await readFile(file, "utf8"), replacement);
    assert.equal(values.size, 0);
  },
);
