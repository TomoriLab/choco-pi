import { lstat, readFile, unlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { compile, map, num, obj, str } from "@earendil-works/pi-schema";
import { readAgentSettings, updateAgentSettings } from "./agent-settings.ts";
import { jsonObjectOf, parseJsonValue, type JsonObject } from "./json.ts";
import { errorCode } from "./value-guards.ts";

const oauthValues = compile(
  map(obj({ access: str(), refresh: str(), expires: num() }, { open: true })),
).check;
const apiValues = compile(map(str())).check;

export async function readPrivateFile(file: string): Promise<string | undefined> {
  let info;
  try {
    info = await lstat(file);
  } catch (error) {
    if (errorCode(error) === "ENOENT") return undefined;
    throw error;
  }
  if (!info.isFile() || info.nlink !== 1 || info.uid !== process.getuid?.())
    throw new Error(
      "Keyring storage requires a regular auth.json or legacy file owned by the current user without links.",
    );
  return readFile(file, "utf8");
}

export function parseDocument(text: string): JsonObject {
  try {
    const result = jsonObjectOf(parseJsonValue(text.replace(/^\uFEFF/u, "")));
    if (result) return result;
  } catch {
    throw new Error("Invalid credential data. The original was not modified.");
  }
  throw new Error("Expected a credential object.");
}

export async function legacyCredentials(dir: string, existing: string | undefined) {
  const marker = join(dir, "auth.json.legacy-pending");
  const pending = await readPrivateFile(marker);
  if (existing !== undefined && pending === undefined) return undefined;
  if (existing !== undefined && existing !== pending)
    throw new Error("Credential index changed during legacy migration. Legacy data preserved.");
  const file = join(dir, "oauth.json");
  const original = await readPrivateFile(file);
  const oauth = original === undefined ? {} : parseDocument(original);
  const settings = await readAgentSettings(dir);
  if (settings.kind === "invalid")
    throw new Error("Cannot check legacy credentials in settings.json.");
  const keys = settings.kind === "ok" ? settings.document.apiKeys : undefined;
  if (!oauthValues(oauth) || (keys !== undefined && !apiValues(keys)))
    throw new Error("Invalid legacy credentials. Migration stopped.");
  if (keys !== undefined) await readPrivateFile(join(dir, "settings.json"));
  const entries = new Map<string, JsonObject>();
  if (keys !== undefined) {
    for (const [name, key] of Object.entries(keys)) entries.set(name, { type: "api_key", key });
  }
  for (const [name, value] of Object.entries(oauth)) entries.set(name, { ...value, type: "oauth" });
  return {
    entries,
    async prepare(index: JsonObject, held: () => void) {
      const settingsNow = await readAgentSettings(dir);
      const current = settingsNow.kind === "ok" ? settingsNow.document.apiKeys : undefined;
      if (
        settingsNow.kind === "invalid" ||
        !isDeepStrictEqual(current, keys) ||
        (await readPrivateFile(file)) !== original
      )
        throw new Error("Legacy credentials changed. Retry migration.");
      held();
      if (pending !== undefined) await unlink(marker);
      await writeFile(marker, JSON.stringify(index, null, 2) + "\n", {
        flag: "wx",
        mode: 0o600,
        flush: true,
      });
    },
    async finish(held: () => void) {
      if (keys !== undefined) {
        await updateAgentSettings(dir, (current) => {
          held();
          if (!isDeepStrictEqual(current.apiKeys, keys))
            throw new Error("Legacy API keys changed. Retry migration.");
          delete current.apiKeys;
          return current;
        });
      }
      if (original !== undefined) {
        if ((await readPrivateFile(file)) !== original)
          throw new Error("Legacy OAuth credentials changed. Retry migration.");
        held();
        await unlink(file);
      }
      held();
      if (pending !== undefined || entries.size > 0) await unlink(marker);
    },
  };
}
