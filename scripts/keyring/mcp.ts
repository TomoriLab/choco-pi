import { createCipheriv, createDecipheriv, randomBytes, randomUUID } from "node:crypto";
import { lstat, readFile, realpath, rename, unlink, writeFile } from "node:fs/promises";
import { basename, join, resolve } from "node:path";
import { promisify } from "node:util";
import { withAuthFileLock } from "@choco-pi/shared/auth-file-lock";
import { parseJsonValue } from "@choco-pi/shared/json";
import { systemKeyring, type SecretStore } from "@choco-pi/shared/keyring";
import { isRuntimeRecord, isString, type RuntimeValue } from "@choco-pi/shared/runtime-values";
import { errorCode } from "@choco-pi/shared/value-guards";
import { compile, lit, map, obj, str, type Static } from "@earendil-works/pi-schema";
import { FileAuthStorageBackend } from "./pi-compat.ts";
import { mcpUsage } from "./mcp-usage.ts";

const FILE = "mcp-auth.json";
const FORMAT = "choco-pi-mcp-v1";
const envelope = obj({ format: lit(FORMAT), key_id: str(), payload: str() });
const isEnvelope = compile(envelope).check;
const isStates = compile(map(obj({}, { open: true }))).check;
const hostMethods = Object.getOwnPropertyDescriptors(FileAuthStorageBackend.prototype);

interface McpKey {
  id: string;
  bytes: Buffer;
}

function invalidData(): Error {
  return new Error("Cannot verify mcp-auth.json. Check the profile and its system keyring.");
}

function parse(text: string) {
  try {
    const data = parseJsonValue(text);
    if (isEnvelope(data) || isStates(data)) return data;
  } catch {
    throw invalidData();
  }
  throw invalidData();
}

function encrypt(text: string, key: McpKey): string {
  const iv = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", key.bytes, iv);
  cipher.setAAD(Buffer.from(`${FORMAT}:${key.id}`));
  const payload = Buffer.concat([iv, cipher.update(text), cipher.final(), cipher.getAuthTag()]);
  return JSON.stringify({ format: FORMAT, key_id: key.id, payload: payload.toString("base64") });
}

function decrypt(data: Static<typeof envelope>, key: McpKey): string {
  const payload = Buffer.from(data.payload, "base64");
  if (
    data.key_id !== key.id ||
    payload.length < 30 ||
    payload.toString("base64") !== data.payload
  ) {
    throw invalidData();
  }
  try {
    const decipher = createDecipheriv("aes-256-gcm", key.bytes, payload.subarray(0, 12));
    decipher.setAAD(Buffer.from(`${FORMAT}:${key.id}`));
    decipher.setAuthTag(payload.subarray(-16));
    const result = Buffer.concat([decipher.update(payload.subarray(12, -16)), decipher.final()]);
    return result.toString("utf8");
  } catch {
    throw invalidData();
  }
}

async function present(path: string): Promise<boolean> {
  try {
    const info = await lstat(path);
    if (
      basename(path) === FILE &&
      (!info.isFile() || info.nlink !== 1 || info.uid !== process.getuid?.())
    ) {
      throw invalidData();
    }
    return true;
  } catch (error) {
    if (errorCode(error) === "ENOENT") return false;
    throw error;
  }
}

function restart(): Error {
  return new Error(
    "MCP credentials changed or are unavailable. Restart choco-pi or run choco-pi mcp login.",
  );
}

async function readCurrent(file: string): Promise<string> {
  if (!(await present(file))) throw restart();
  return readFile(file, "utf8");
}

async function unlock(file: string, secrets: SecretStore, id: string): Promise<McpKey> {
  const encoded = await secrets.read(id);
  const bytes = Buffer.from(encoded, "base64");
  if (bytes.length !== 32 || bytes.toString("base64") !== encoded) throw invalidData();
  const key = { id, bytes };
  return withAuthFileLock(file, async (assertHeld) => {
    const current = parse(await readCurrent(file));
    if (!isEnvelope(current)) throw invalidData();
    decrypt(current, key);
    assertHeld();
    return key;
  });
}

async function prepareKey(
  file: string,
  secrets: SecretStore,
  create: boolean,
): Promise<McpKey | undefined> {
  const existing = (await present(file))
    ? await withAuthFileLock(file, () => readCurrent(file))
    : "{}";
  const data = parse(existing);
  if (isEnvelope(data)) return unlock(file, secrets, data.key_id);
  if (!create && !Object.keys(data).length) return undefined;

  const key = { id: randomUUID(), bytes: await promisify(randomBytes)(32) };
  const temporary = `${file}.${randomUUID()}.tmp`;
  let published = false;
  try {
    await secrets.write(key.id, key.bytes.toString("base64"));
    await writeFile(temporary, encrypt(existing, key), { mode: 0o600, flag: "wx", flush: true });
    const winner = await withAuthFileLock(file, async (assertHeld) => {
      const current = await readCurrent(file);
      const parsed = parse(current);
      if (isEnvelope(parsed)) return parsed.key_id;
      if (current !== existing) throw restart();
      assertHeld();
      await rename(temporary, file);
      published = true;
      return undefined;
    });
    if (winner !== undefined) return await unlock(file, secrets, winner);
    return key;
  } finally {
    if (!published) await Promise.allSettled([unlink(temporary), secrets.remove(key.id)]);
  }
}

function backendPath(backend: RuntimeValue): string {
  if (!isRuntimeRecord(backend) || !isString(backend.authPath)) throw invalidData();
  return resolve(backend.authPath);
}

type Operation<T> = (current: string | undefined) => { result: T; next?: string };

export async function installMcpKeyring(
  agentDir: string,
  store = systemKeyring,
  args = process.argv.slice(2),
): Promise<void> {
  const piWithLock = hostMethods.withLock?.value;
  const piWithLockAsync = hostMethods.withLockAsync?.value;
  if (!piWithLock || !piWithLockAsync) throw new Error("Unsupported Pi MCP storage backend.");
  const file = resolve(agentDir, FILE);
  let key: McpKey | undefined;
  FileAuthStorageBackend.prototype.withLockAsync = function (operation, options) {
    if (basename(backendPath(this)) === FILE) {
      return Promise.reject(new Error("Unsupported Pi MCP asynchronous credential operation."));
    }
    return piWithLockAsync.bind(this)(operation, options);
  };
  FileAuthStorageBackend.prototype.withLock = function <T>(operation: Operation<T>): T {
    const path = backendPath(this);
    const lock = piWithLock.bind(this);
    if (basename(path) !== FILE) return lock(operation);
    if (path !== file) throw invalidData();
    const currentKey = key;
    if (!currentKey) throw restart();
    return lock((current) => {
      const data = parse(current ?? "");
      if (!isEnvelope(data)) throw invalidData();
      if (data.key_id !== currentKey.id) throw restart();
      const { result, next } = operation(decrypt(data, currentKey));
      return { result, next: next === undefined ? undefined : encrypt(next, currentKey) };
    });
  };
  const usage = await mcpUsage(agentDir, args);
  if (usage === "skip" || (usage === "existing" && !(await present(file)))) return;
  key = await prepareKey(file, store(join(await realpath(agentDir), FILE)), usage === "create");
}
