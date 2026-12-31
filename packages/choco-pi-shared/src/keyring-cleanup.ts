import { randomUUID } from "node:crypto";
import { lstat, readFile, rename, rm, writeFile } from "node:fs/promises";
import { arr, compile, obj, str, type Static } from "@earendil-works/pi-schema";
import { lock } from "proper-lockfile";
import { parseJsonValue } from "./json.ts";
import type { SecretStore } from "./keyring.ts";
import { errorCode } from "./value-guards.ts";

const itemSchema = obj({
  slot: str(),
  id: str({ pattern: "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$" }),
});
export type KeyringItem = Static<typeof itemSchema>;
const isQueue = compile(arr(itemSchema)).check;
export type StageKeyringItem = (item: KeyringItem) => Promise<void>;
const WARNING = "choco-pi: Keyring cleanup pending. Unlock the keyring and retry.";

async function readQueue(path: string): Promise<KeyringItem[]> {
  try {
    const info = await lstat(path);
    if (info.isFile() && info.nlink === 1 && info.uid === process.getuid?.()) {
      const data = parseJsonValue(await readFile(path, "utf8"));
      if (isQueue(data)) return data;
    }
  } catch (error) {
    if (errorCode(error) === "ENOENT") return [];
  }
  throw new Error("Invalid keyring cleanup record.");
}

async function persist(path: string, entries: KeyringItem[]): Promise<void> {
  if (!entries.length) {
    await rm(path, { force: true });
    return;
  }
  const temp = path + "." + randomUUID() + ".tmp";
  try {
    await writeFile(temp, JSON.stringify(entries) + "\n", { mode: 0o600, flag: "wx", flush: true });
    await rename(temp, path);
  } finally {
    await rm(temp, { force: true }).catch(() => undefined);
  }
}

async function clean(
  path: string,
  queue: KeyringItem[],
  storeFor: (slot: string) => SecretStore,
  isReferenced: (item: KeyringItem) => Promise<boolean>,
  held: () => void,
): Promise<void> {
  const pending: KeyringItem[] = [];
  for (const [index, item] of queue.entries()) {
    try {
      held();
      if (await isReferenced(item)) continue;
      held();
      await storeFor(item.slot).remove(item.id);
    } catch {
      pending.push(...queue.slice(index));
      break;
    }
  }
  held();
  await persist(path, pending);
  if (pending.length) console.error(WARNING);
}

export async function withKeyringLock<T>(
  file: string,
  work: (held: () => void) => Promise<T>,
): Promise<T> {
  let compromised = false;
  const held = () => {
    if (compromised) throw new Error("Lost the keyring storage lock.");
  };
  const release = await lock(file, {
    realpath: false,
    stale: 30000,
    retries: { retries: 40, minTimeout: 20, maxTimeout: 900 },
    onCompromised: () => {
      compromised = true;
    },
  });
  try {
    return await work(held);
  } finally {
    await release().catch(() => undefined);
  }
}

export async function withKeyringCleanup<T>(
  file: string,
  storeFor: (slot: string) => SecretStore,
  isReferenced: (item: KeyringItem) => Promise<boolean>,
  work: (stage: StageKeyringItem, held: () => void) => Promise<T>,
  lockTarget = file + ".keyring-cleanup.json",
): Promise<T> {
  const path = file + ".keyring-cleanup.json";
  return withKeyringLock(lockTarget, async (held) => {
    const queue = await readQueue(path);
    const stage: StageKeyringItem = async (item) => {
      held();
      if (!isQueue([item])) throw new Error("Invalid keyring cleanup item.");
      if (queue.some((entry) => entry.slot === item.slot && entry.id === item.id)) return;
      queue.push(item);
      await persist(path, queue);
    };
    try {
      return await work(stage, held);
    } finally {
      if (queue.length)
        await clean(path, queue, storeFor, isReferenced, held).catch(() => {
          console.error(WARNING);
        });
    }
  });
}
