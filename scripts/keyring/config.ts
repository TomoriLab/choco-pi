import { randomUUID } from "node:crypto";
import { rename, unlink, writeFile } from "node:fs/promises";
import { join, dirname } from "node:path";
import {
  configRoot,
  fingerprint,
  snapshot,
  checkDirectory,
  type ConfigOptions,
  type FileName,
  type Snapshot,
} from "./config-files.ts";
import { prepareLedger, recordMigration, configScope } from "./config-cleanup.ts";
import {
  jsonObjectOf,
  parseJsonValue,
  type JsonObject,
  type JsonData,
} from "@choco-pi/shared/json";
import { systemKeyring, type SecretStore } from "@choco-pi/shared/keyring";
import { isString } from "@choco-pi/shared/value-guards";
import { withKeyringLock } from "@choco-pi/shared/keyring-cleanup";

export { listUnusedConfiguredSecrets, removeUnusedConfiguredSecret } from "./config-cleanup.ts";

const sensitiveHeader =
  /(?:^|[-_])(?:authorization|cookie|(?:api|auth|secret|private|access|subscription)[-_]?key|token|secret|password|bearer|auth|signature)$/iu;
const sensitiveEnv =
  /(?:^|_)(?:api_?key|access_key|secret_key|auth_key|private_key|signing_key|token|password|passwd|secret|credential|bearer|authorization|cookie)$/iu;
const nonSecretToken =
  /(?:^|_)(?:max|min|limit|count|budget|input|output|total|per|price|cost|first|last)_token$/iu;

type Target = { parent: JsonObject; key: string; value: string; scope: string };

function collect(targets: Target[], parent: JsonObject, key: string, path: string[]): void {
  const value = parent[key];
  if (value === undefined) return;
  if (!isString(value)) throw new Error("Invalid credential field.");
  if (
    !value ||
    value.startsWith("!") ||
    /\$(?:[A-Za-z_]|\{[A-Za-z_][A-Za-z0-9_]*\})/u.test(value.replace(/\$[$!]/gu, ""))
  )
    return;
  if (value !== value.trim() || value.includes("\0"))
    throw new Error("Unsupported whitespace in credential.");
  targets.push({
    parent,
    key,
    value: value.replace(/\$([$!])/gu, "$1"),
    scope: JSON.stringify([...path, key]),
  });
}

function object(value: JsonData | undefined): JsonObject {
  const parsed = jsonObjectOf(value);
  if (!parsed) throw new Error("Invalid configuration object.");
  return parsed;
}

function collectHeaders(targets: Target[], record: JsonObject, path: string[]): void {
  if (record.headers === undefined) return;
  const headers = object(record.headers);
  for (const key of Object.keys(headers)) {
    if (sensitiveHeader.test(key)) collect(targets, headers, key, [...path, "headers"]);
  }
}

function collectModelHeaders(targets: Target[], record: JsonObject, path: string[]): void {
  if (record.models !== undefined) {
    if (!Array.isArray(record.models)) throw new Error("Invalid models array.");
    for (const [index, model] of record.models.entries())
      collectHeaders(targets, object(model), [...path, "models", String(index)]);
  }
  for (const group of ["modelOverrides", "imageModelOverrides", "classifierModelOverrides"]) {
    if (record[group] === undefined) continue;
    for (const [id, model] of Object.entries(object(record[group])))
      collectHeaders(targets, object(model), [...path, group, id]);
  }
}

function collectMcp(targets: Target[], record: JsonObject, path: string[]): void {
  const oauth = isString(record.url) ? jsonObjectOf(record.oauth) : undefined;
  if (oauth) collect(targets, oauth, "clientSecret", [...path, "oauth"]);
  if (!isString(record.command) || record.url !== undefined || record.env === undefined) return;
  const env = object(record.env);
  for (const key of Object.keys(env)) {
    if (sensitiveEnv.test(key) && !nonSecretToken.test(key))
      collect(targets, env, key, [...path, "env"]);
  }
}

function entries(document: JsonObject, name: FileName): Target[] {
  const root = name === "models.json" ? "providers" : "mcpServers";
  const targets: Target[] = [];
  if (document[root] === undefined) return targets;
  for (const [id, entry] of Object.entries(object(document[root]))) {
    const record = object(entry);
    if (name === "models.json") collect(targets, record, "apiKey", [root, id]);
    if (name === "mcp.json") collectMcp(targets, record, [root, id]);
    if (name === "models.json" || isString(record.url)) collectHeaders(targets, record, [root, id]);
    if (name === "models.json") collectModelHeaders(targets, record, [root, id]);
  }
  return targets;
}

async function publish(before: Snapshot, document: JsonObject, held: () => void): Promise<void> {
  await checkDirectory(dirname(before.file));
  const temp = before.file + "." + randomUUID() + ".tmp";
  try {
    await writeFile(temp, JSON.stringify(document, null, 2) + "\n", {
      mode: 0o600,
      flag: "wx",
      flush: true,
    });
    const current = await snapshot(before.file);
    if (
      !current ||
      current.inode !== before.inode ||
      current.changed !== before.changed ||
      current.content !== before.content
    )
      throw new Error("Configuration changed.");
    held();
    await rename(temp, before.file);
  } finally {
    await unlink(temp).catch(() => undefined);
  }
}

async function migrateFile(
  before: Snapshot,
  name: FileName,
  ledger: string,
  create: typeof systemKeyring,
  held: () => void,
): Promise<number> {
  const document = object(parseJsonValue(before.content.replace(/^\uFEFF/u, "")));
  const targets = entries(document, name);
  if (!targets.length) return 0;
  await prepareLedger(ledger);
  const staged = new Map<string, { store: SecretStore; marker: string }>();
  try {
    for (const target of targets) {
      const field = fingerprint(target.scope);
      const scope = configScope(before.file, field);
      const hash = fingerprint(scope);
      const id = randomUUID();
      const store = create(scope);
      held();
      const marker = await recordMigration(ledger, name, id, field);
      staged.set(id, { store, marker });
      await store.write(id, target.value);
      target.parent[target.key] =
        "!/usr/bin/secret-tool lookup application choco-pi profile " + hash + " id " + id;
    }
    await publish(before, document, held);
  } catch (error) {
    await Promise.allSettled(
      Array.from(staged, async ([id, { store, marker }]) => {
        await store.remove(id);
        await unlink(marker);
      }),
    );
    throw error;
  }
  return targets.length;
}

export async function migrateConfiguredSecrets(
  agentDir: string,
  create: typeof systemKeyring = systemKeyring,
  options: ConfigOptions = {},
): Promise<number> {
  const location = await configRoot(agentDir, options);
  if (!location) return 0;
  return withKeyringLock(location.ledger, async (held) => {
    let count = 0;
    const files = new Map<FileName, Snapshot>();
    for (const name of ["models.json", "mcp.json"] as const) {
      const before = await snapshot(join(location.root, name), location.project);
      if (before) files.set(name, before);
    }
    for (const [name, before] of files) {
      try {
        count += await migrateFile(before, name, location.ledger, create, held);
      } catch {
        throw new Error(
          "Could not migrate " +
            name +
            ". Check the file, concurrent edits and the system keyring. Migrated " +
            String(count) +
            " earlier entries.",
        );
      }
    }
    return count;
  });
}
