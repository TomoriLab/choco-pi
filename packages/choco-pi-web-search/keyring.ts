import { randomUUID } from "node:crypto";
import { basename, dirname, join } from "node:path";
import { lstat, mkdir, readFile, realpath, rename, unlink, writeFile } from "node:fs/promises";
import {
  readChocoPiSectionResult,
  patchChocoPiSection,
  updateChocoPiSection,
  type SettingsPatch,
  type SettingsObject,
} from "@choco-pi/shared/agent-settings";
import { isJsonObject, jsonObjectOf, parseJsonValue } from "@choco-pi/shared/json";
import { keyringEnabled } from "@choco-pi/shared/keyring-auth";
import { systemKeyring, type SecretStore } from "@choco-pi/shared/keyring";
import {
  withKeyringCleanup,
  type KeyringItem,
  type StageKeyringItem,
} from "@choco-pi/shared/keyring-cleanup";
import { errorCode } from "@choco-pi/shared/value-guards";
import { isStringValue } from "./value-guards.ts";

const fields = ["openaiApiKey", "exaApiKey", "kagiApiKey", "datalabApiKey"] as const;
type Keyring = typeof systemKeyring;
const prefix = "keyring:";
const escapedSuffix = ":literal";
const environmentReference = /^\$(?:[A-Za-z_][A-Za-z0-9_]*|\{[A-Za-z_][A-Za-z0-9_]*\})$/u;

function escaped(source: string): boolean {
  return source.startsWith("$$") || source.startsWith("$!");
}

function itemId(reference: string): string {
  return reference.slice(prefix.length).replace(/:literal$/u, "");
}

export function keyringOverridesEnvironment(source: string): boolean {
  return source.endsWith(escapedSuffix);
}

function isLiteral(value: SettingsPatch[string]): value is string {
  if (value === undefined || value === null) return false;
  if (!isStringValue(value)) throw new Error("Invalid web search API key setting.");
  const source = value.trim();
  if (
    source.startsWith(prefix) &&
    !/^keyring:[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}(:literal)?$/u.test(
      source,
    )
  )
    throw new Error("Invalid web search keyring reference.");
  if (source.startsWith("$") && !escaped(source)) {
    if (!environmentReference.test(source))
      throw new Error("Invalid web search environment reference.");
    return false;
  }
  return source !== "" && !source.startsWith(prefix) && !source.startsWith("!");
}

export function hasLiteralWebSearchKeys(section: SettingsPatch): boolean {
  return fields.some((field) => isLiteral(section[field]));
}

function scopedStore(root: string, slot: string, keyring: Keyring) {
  if (!fields.some((field) => field === slot)) throw new Error("Invalid web search keyring field.");
  return keyring(root + "\0webSearch\0" + slot);
}

export async function readWebSearchKey(
  agentDir: string,
  provider: string,
  source: string,
  keyring: Keyring = systemKeyring,
): Promise<string> {
  const field = fields.find((name) => name === provider.toLowerCase() + "ApiKey");
  if (!field || !keyringEnabled()) throw new Error("System keyring unavailable for web search.");
  const store = scopedStore(await realpath(agentDir), field, keyring);
  return store.read(itemId(source));
}

function refersTo(section: SettingsObject, { slot, id }: KeyringItem): boolean {
  const source = section[slot];
  return isStringValue(source) && source.trim().startsWith(prefix) && itemId(source.trim()) === id;
}

async function searchSettings(agentDir: string): Promise<SettingsObject> {
  const snapshot = await readChocoPiSectionResult(agentDir, "webSearch");
  if (snapshot.kind === "invalid") throw new Error(snapshot.diagnostic);
  const section = snapshot.kind === "ok" ? snapshot.value : {};
  if (!isJsonObject(section)) throw new Error("chocoPi.webSearch is not a JSON object");
  return section;
}

async function protectKeys(
  config: SettingsPatch,
  previous: SettingsObject,
  storeFor: (slot: string) => SecretStore,
  stage: StageKeyringItem,
): Promise<SettingsPatch> {
  const next = { ...config };
  for (const slot of fields) {
    if (!Object.hasOwn(config, slot)) continue;
    const old = previous[slot];
    const value = config[slot];
    if (old !== value && isStringValue(old) && old.trim().startsWith(prefix))
      await stage({ slot, id: itemId(old.trim()) });
    if (!isLiteral(value)) continue;
    const id = randomUUID();
    const raw = value.trim();
    const literal = escaped(raw);
    await stage({ slot, id });
    await storeFor(slot).write(id, literal ? raw.slice(1) : raw);
    next[slot] = prefix + id + (literal ? escapedSuffix : "");
  }
  return next;
}

export async function saveProtectedWebSearchSettings(
  agentDir: string,
  patch: SettingsPatch,
  keyring: Keyring = systemKeyring,
): Promise<SettingsObject> {
  if (
    !fields.some((field) => Object.hasOwn(patch, field)) &&
    !hasLiteralWebSearchKeys(await searchSettings(agentDir))
  )
    return patchChocoPiSection(agentDir, "webSearch", patch);
  await mkdir(agentDir, { recursive: true, mode: 0o700 });
  const root = await realpath(agentDir);
  const storeFor = (slot: string) => scopedStore(root, slot, keyring);
  return withKeyringCleanup(
    join(root, "settings.json"),
    storeFor,
    async (item) => refersTo(await searchSettings(root), item),
    async (stage, held) => {
      const base = await searchSettings(root);
      const changes = { ...patch };
      for (const field of fields) {
        if (!Object.hasOwn(changes, field) && isLiteral(base[field])) changes[field] = base[field];
      }
      const prepared = await protectKeys(changes, base, storeFor, stage);
      const stored = await updateChocoPiSection(root, "webSearch", (current) => {
        held();
        const next = current === undefined ? {} : jsonObjectOf(current);
        if (!next) throw new Error("chocoPi.webSearch is not a JSON object");
        for (const field of fields) {
          if (next[field] !== base[field])
            throw new Error("Web search credentials changed during the update. Please retry.");
        }
        return Object.fromEntries(
          Object.entries({ ...next, ...prepared }).filter(
            (entry): entry is [string, SettingsObject[string]] => entry[1] !== undefined,
          ),
        );
      });
      if (!isJsonObject(stored)) throw new Error("Web search settings update failed.");
      return stored;
    },
  );
}

async function protectLegacy(agentDir: string, file: string, keyring: Keyring): Promise<boolean> {
  let info;
  try {
    info = await lstat(file);
  } catch (error) {
    if (errorCode(error) === "ENOENT") return false;
    throw error;
  }
  if (!info.isFile() || info.nlink !== 1 || info.uid !== process.getuid?.())
    throw new Error("Expected a private, regular web search configuration file.");
  const text = await readFile(file, "utf8");
  const config = parseJsonValue(text.replace(/^\uFEFF/u, ""));
  if (!isJsonObject(config) || !hasLiteralWebSearchKeys(config)) return true;
  await mkdir(agentDir, { recursive: true, mode: 0o700 });
  const root = await realpath(agentDir);
  const storeFor = (slot: string) => scopedStore(root, slot, keyring);
  const legacy = join(await realpath(dirname(file)), basename(file));
  await withKeyringCleanup(
    legacy,
    storeFor,
    async (item) => {
      const current = jsonObjectOf(
        parseJsonValue((await readFile(legacy, "utf8")).replace(/^\uFEFF/u, "")),
      );
      if (!current) throw new Error("Invalid legacy search configuration.");
      return refersTo(current, item);
    },
    async (stage, held) => {
      const prepared = await protectKeys(config, {}, storeFor, stage);
      const temporary = legacy + "." + randomUUID() + ".tmp";
      try {
        await writeFile(temporary, JSON.stringify(prepared, null, 2) + "\n", {
          mode: 0o600,
          flag: "wx",
          flush: true,
        });
        if ((await readFile(legacy, "utf8")) !== text)
          throw new Error("Legacy web search configuration changed. Please retry.");
        held();
        await rename(temporary, legacy);
      } finally {
        await unlink(temporary).catch(() => undefined);
      }
    },
  );
  return true;
}

export async function migrateWebSearchKeys(
  agentDir: string,
  legacyPaths: readonly string[],
  keyring: Keyring = systemKeyring,
): Promise<void> {
  if (!keyringEnabled()) return;
  const section = await readChocoPiSectionResult(agentDir, "webSearch");
  if (section.kind === "invalid") return;
  if (section.kind === "ok") {
    if (isJsonObject(section.value) && hasLiteralWebSearchKeys(section.value))
      await saveProtectedWebSearchSettings(agentDir, {}, keyring);
    return;
  }
  for (const file of legacyPaths) {
    try {
      if (await protectLegacy(agentDir, file, keyring)) return;
    } catch {
      throw new Error(
        "Cannot move legacy web search credentials to the system keyring. Check the file and unlock the keyring.",
      );
    }
  }
}
