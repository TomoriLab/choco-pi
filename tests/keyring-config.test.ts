import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, stat, symlink, link, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";
import type { SecretStore } from "@choco-pi/shared/keyring";
import {
  migrateConfiguredSecrets,
  listUnusedConfiguredSecrets,
  removeUnusedConfiguredSecret,
} from "../scripts/keyring/config.ts";

async function fixture(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "keyring-config-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const values = new Map<string, string>();
  const stores = (scope: string): SecretStore => {
    const profile = createHash("sha256").update(scope).digest("hex");
    return {
      read: (id) => Promise.resolve(values.get(profile + id) ?? ""),
      write: (id, value) => {
        values.set(profile + id, value);
        return Promise.resolve();
      },
      remove: (id) => {
        values.delete(profile + id);
        return Promise.resolve();
      },
    };
  };
  return { dir, models: join(dir, "models.json"), mcp: join(dir, "mcp.json"), values, stores };
}

test("explicit migration protects only literal keys, headers and client secrets and uses fixed secret-tool commands", async (t) => {
  const { dir, models, mcp, values, stores } = await fixture(t);
  await writeFile(
    models,
    JSON.stringify({
      providers: {
        "name;$(ignored)": {
          apiKey: "fake-key",
          headers: {
            "X-Api-Key": "fake-header",
            "X-Route": "unchanged",
            Authorization: "Bearer ${TOKEN}",
          },
        },
        named: {
          apiKey: "$API_KEY",
          models: [{ id: "text", headers: { authorization: "fake-model" } }],
          imageModelOverrides: { image: { headers: { "X-API-KEY": "fake-override" } } },
        },
        command: { apiKey: "!existing" },
      },
    }),
  );
  await writeFile(
    mcp,
    JSON.stringify({
      mcpServers: {
        one: {
          url: "https://example.invalid",
          headers: { Authorization: "Bearer fake-mcp" },
          oauth: { clientSecret: "fake-secret" },
        },
        two: { headers: { "X-Auth-Token": "$OTHER" } },
      },
    }),
  );
  assert.equal(await migrateConfiguredSecrets(dir, stores), 6);
  const output = (await readFile(models, "utf8")) + (await readFile(mcp, "utf8"));
  assert.doesNotMatch(output, /fake-/u);
  for (const preserved of [
    "Bearer ${TOKEN}",
    "$API_KEY",
    "!existing",
    "unchanged",
    "name;$(ignored)",
    "$OTHER",
    "https://example.invalid",
  ])
    assert.ok(output.includes(preserved));
  const commands = Array.from(
    output.matchAll(
      /"!\/usr\/bin\/secret-tool lookup application choco-pi profile ([0-9a-f]{64}) id ([a-f0-9-]{36})"/gu,
    ),
  );
  assert.equal(commands.length, 6);
  assert.deepEqual(
    commands.map(([, scope, id]) => values.get(scope + id)),
    ["fake-key", "fake-header", "fake-model", "fake-override", "Bearer fake-mcp", "fake-secret"],
  );
  assert.equal(await migrateConfiguredSecrets(dir, stores), 0);
  assert.equal(values.size, 6);
  assert.equal((await stat(models)).mode & 0o777, 0o600);
});

test("missing and linked files are skipped and invalid JSON never appears in diagnostics", async (t) => {
  const { dir, models, mcp, values, stores } = await fixture(t);
  assert.equal(await migrateConfiguredSecrets(dir, stores), 0);
  const source = join(dir, "source");
  const input = JSON.stringify({ providers: { one: { apiKey: "fixture" } } });
  await writeFile(source, input);
  await symlink(source, models);
  await link(source, mcp);
  assert.equal(await migrateConfiguredSecrets(dir, stores), 0);
  assert.equal(await readFile(source, "utf8"), input);
  assert.equal(values.size, 0);
  await rm(mcp);
  const invalid = '{"bad": synthetic-invalid-key}';
  await writeFile(mcp, invalid);
  await assert.rejects(
    migrateConfiguredSecrets(dir, stores),
    (error) =>
      error instanceof Error &&
      !error.message.includes("synthetic-invalid-key") &&
      error.message.includes("mcp.json"),
  );
  assert.equal(await readFile(mcp, "utf8"), invalid);
});

test("failed writes and concurrent edits preserve credentials and discard staged secrets", async (t) => {
  const { dir, models, values, stores } = await fixture(t);
  const input = JSON.stringify({
    providers: { one: { apiKey: "synthetic-key", headers: { Authorization: "synthetic-header" } } },
  });
  await writeFile(models, input);
  await assert.rejects(
    migrateConfiguredSecrets(dir, (scope) => {
      const store = stores(scope);
      return {
        ...store,
        write: (id, key) =>
          values.size === 0 ? store.write(id, key) : Promise.reject(new Error(key)),
      };
    }),
    (error) => error instanceof Error && !error.message.includes("synthetic-header"),
  );
  assert.equal(await readFile(models, "utf8"), input);
  assert.equal(values.size, 0);
  await assert.rejects(
    migrateConfiguredSecrets(dir, (scope) => {
      const store = stores(scope);
      return {
        ...store,
        async write(id, key) {
          await store.write(id, key);
          await writeFile(models, "{}");
        },
      };
    }),
    /models\.json/u,
  );
  assert.equal(await readFile(models, "utf8"), "{}");
  assert.equal(values.size, 0);
});

test("stdio server secrets and custom authentication headers move without copying ordinary variables or changing interpolations", async (t) => {
  const { dir, mcp, stores, values } = await fixture(t);
  await writeFile(
    mcp,
    JSON.stringify({
      mcpServers: {
        cli: {
          command: "fixture",
          env: {
            GITHUB_TOKEN: "fake-token",
            SERVICE_API_KEY: "fake-key",
            AUTH_PASSWORD: "fake-password",
            AWS_SECRET_ACCESS_KEY: "fake-aws",
            PRIVATE_KEY: "fake-pem",
            AUTH_TOKEN: "$ENV",
            MCP_SECRET: "!unchanged",
            SESSION_TOKEN: "Bearer ${ENV}",
            PORT: "4200",
            ENABLE_TOKEN_CACHE: "0",
            TOKEN_PATH: "/keep",
            MAX_TOKEN: "200",
            MAX_TOKENS: "123",
            GOOGLE_APPLICATION_CREDENTIALS: "/keep-google.json",
          },
        },
        web: {
          url: "https://example.invalid",
          headers: {
            "X-Custom-Api-Key": "fake-custom",
            "X-Vendor-Token": "fake-bearer",
            "X-Tenant-ID": "unchanged",
          },
        },
      },
    }),
  );
  assert.equal(await migrateConfiguredSecrets(dir, stores), 7);
  const saved = await readFile(mcp, "utf8");
  assert.doesNotMatch(saved, /fake-/);
  for (const kept of [
    "!unchanged",
    "$ENV",
    "Bearer ${ENV}",
    "/keep",
    "4200",
    "200",
    "123",
    "unchanged",
  ])
    assert.ok(saved.includes(kept));
  assert.equal(values.size, 7);
});

test("project migration only targets the current .pi directory when explicitly requested", async (t) => {
  const { dir, models, stores, values } = await fixture(t);
  const project = join(dir, "project");
  const hidden = join(project, ".pi");
  await mkdir(hidden, { recursive: true });
  const source = JSON.stringify({ providers: { one: { apiKey: "fake-project" } } });
  const localModel = join(hidden, "models.json");
  await writeFile(localModel, source);
  const localMcp = join(hidden, "mcp.json");
  await writeFile(
    localMcp,
    JSON.stringify({
      mcpServers: {
        stdio: { command: "fixture", env: { PERSONAL_ACCESS_TOKEN: "fake-project-token" } },
      },
    }),
  );
  const previous = process.cwd();
  process.chdir(project);
  try {
    assert.equal(await migrateConfiguredSecrets(dir, stores), 0);
    assert.equal(await readFile(localModel, "utf8"), source);
    const global = JSON.stringify({ providers: { one: { apiKey: "global-original" } } });
    await writeFile(models, global);
    assert.equal(await migrateConfiguredSecrets(dir, stores, { project: true }), 2);
    assert.equal(await readFile(models, "utf8"), global);
    assert.doesNotMatch(await readFile(localModel, "utf8"), /fake-project/);
    assert.doesNotMatch(await readFile(localMcp, "utf8"), /fake-project-token/);
    assert.equal(values.size, 2);
    await writeFile(localMcp, "{}");
    const unreferenced = await listUnusedConfiguredSecrets(dir, { project: true });
    assert.equal(unreferenced.length, 1);
    assert.deepEqual(await listUnusedConfiguredSecrets(dir), []);
    await assert.rejects(removeUnusedConfiguredSecret(dir, unreferenced[0], {}, stores));
    assert.equal(values.size, 2);
    await removeUnusedConfiguredSecret(dir, unreferenced[0], { project: true }, stores);
    assert.equal(values.size, 1);
  } finally {
    process.chdir(previous);
  }
});

test("project migration refuses redirected directories, symlinked files and hard links", async (t) => {
  const { dir, models, stores, values } = await fixture(t);
  const project = join(dir, "project");
  const hidden = join(project, ".pi");
  await mkdir(project);
  const source = JSON.stringify({ providers: { one: { apiKey: "test-only" } } });
  await writeFile(models, source);
  await symlink(dir, hidden);
  const previous = process.cwd();
  process.chdir(project);
  try {
    const migrate = () => migrateConfiguredSecrets(dir, stores, { project: true });
    await assert.rejects(migrate());
    await rm(hidden);
    await mkdir(hidden);
    const redirected = join(hidden, "models.json");
    await symlink(models, redirected);
    await assert.rejects(migrate());
    await rm(redirected);
    await link(models, redirected);
    await assert.rejects(migrate());
    assert.equal(await readFile(models, "utf8"), source);
    assert.equal(values.size, 0);
  } finally {
    process.chdir(previous);
  }
});

test("cleanup only removes recorded UUIDs after rechecking all references and never trusts a missing or invalid source", async (t) => {
  const { dir, models, mcp, stores, values } = await fixture(t);
  await writeFile(
    mcp,
    JSON.stringify({
      mcpServers: { server: { command: "fixture", env: { SERVICE_TOKEN: "synthetic-token" } } },
    }),
  );
  assert.equal(await migrateConfiguredSecrets(dir, stores), 1);
  const migrated = await readFile(mcp, "utf8");
  assert.deepEqual(await listUnusedConfiguredSecrets(dir), []);
  await rm(mcp);
  assert.deepEqual(await listUnusedConfiguredSecrets(dir), []);
  await writeFile(mcp, "{}");
  const [id] = await listUnusedConfiguredSecrets(dir);
  assert.match(id, /^[0-9a-f-]{36}$/u);
  await assert.rejects(removeUnusedConfiguredSecret(dir, "../../wrong", {}, stores));
  await writeFile(models, JSON.stringify({ providerCopy: migrated }));
  assert.deepEqual(await listUnusedConfiguredSecrets(dir), []);
  await writeFile(models, JSON.stringify({ providers: [] }));
  await assert.rejects(removeUnusedConfiguredSecret(dir, id, {}, stores));
  await writeFile(models, "bad data");
  await assert.rejects(removeUnusedConfiguredSecret(dir, id, {}, stores));
  await writeFile(models, "{}");
  await assert.rejects(
    removeUnusedConfiguredSecret(dir, id, {}, (scope) => {
      const store = stores(scope);
      return {
        ...store,
        async read(item) {
          await writeFile(mcp, migrated);
          return store.read(item);
        },
      };
    }),
  );
  assert.equal(values.size, 1);
  await writeFile(mcp, "{}");
  await removeUnusedConfiguredSecret(dir, id, {}, stores);
  assert.equal(values.size, 0);
  assert.deepEqual(await listUnusedConfiguredSecrets(dir), []);
});

test("cleanup can check the bundled models link but refuses an unknown redirect", async (t) => {
  const { dir, mcp, models, stores, values } = await fixture(t);
  await symlink(join(import.meta.dirname, "../profile/models.json"), models);
  await writeFile(
    mcp,
    JSON.stringify({
      mcpServers: { one: { command: "fixture", env: { PRIVATE_TOKEN: "synthetic-token" } } },
    }),
  );
  assert.equal(await migrateConfiguredSecrets(dir, stores), 1);
  await writeFile(mcp, "{}");
  const [id] = await listUnusedConfiguredSecrets(dir);
  assert.ok(id);
  await rm(models);
  await symlink(mcp, models);
  await assert.rejects(removeUnusedConfiguredSecret(dir, id, {}, stores));
  assert.equal(values.size, 1);
});
