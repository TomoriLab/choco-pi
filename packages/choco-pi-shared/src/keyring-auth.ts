import { isDeepStrictEqual } from "node:util";
import { randomUUID } from "node:crypto";
import { mkdir, realpath, rename, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { compile, obj, oneOf, opt, str } from "@earendil-works/pi-schema";
import { withKeyringCleanup, type StageKeyringItem } from "./keyring-cleanup.ts";
import { legacyCredentials, parseDocument, readPrivateFile } from "./keyring-legacy.ts";
import { jsonObjectOf, type JsonObject } from "./json.ts";
import { MissingKeyringItem, systemKeyring, type SecretStore } from "./keyring.ts";

const reference = compile(
  obj({
    keyring: str({
      pattern: "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
    }),
    type: opt(oneOf(["api_key", "oauth"])),
  }),
).check;

export function keyringEnabled(): boolean {
  return process.platform === "linux" && process.env.CHOCO_PI_KEYRING === "1";
}

function document(text: string | undefined): JsonObject {
  return text ? parseDocument(text) : {};
}

async function readItem(store: SecretStore, id: string) {
  try {
    return parseDocument(await store.read(id));
  } catch (error) {
    if (error instanceof MissingKeyringItem) return undefined;
    throw error;
  }
}

type Transaction = {
  file: string;
  original: string | undefined;
  stage: StageKeyringItem;
  index: JsonObject;
  storeFor: (name: string) => SecretStore;
  held: () => void;
};

async function publish({ file, original, index, held }: Transaction): Promise<void> {
  for (const name of Object.keys(index)) entryOf(index, name);
  const staged = file + "." + randomUUID() + ".tmp";
  try {
    await writeFile(staged, JSON.stringify(index, null, 2) + "\n", {
      flag: "wx",
      mode: 0o600,
      flush: true,
    });
    if ((await readPrivateFile(file)) !== original)
      throw new Error("Credentials changed during the update. Please retry.");
    held();
    await rename(staged, file);
  } catch (error) {
    await rm(staged, { force: true }).catch(() => undefined);
    throw error;
  }
}

function metadata(value: JsonObject, keyring: string): JsonObject {
  const { type } = value;
  return type === "api_key" || type === "oauth" ? { type, keyring } : { keyring };
}

function entryOf(index: JsonObject, name: string) {
  if (!Object.hasOwn(index, name)) return undefined;
  const entry = index[name];
  if (!reference(entry)) throw new Error("Unmigrated or invalid keyring entry. Restart choco-pi.");
  return entry;
}

async function verifyPreviousImport(
  tx: Transaction,
  entries: ReadonlyMap<string, JsonObject>,
): Promise<void> {
  for (const [name, source] of entries) {
    const entry = entryOf(tx.index, name);
    if (!entry || !isDeepStrictEqual(source, await readItem(tx.storeFor(name), entry.keyring)))
      throw new Error("Legacy credentials changed after migration. Source preserved.");
  }
}

type Update = (current: JsonObject | undefined) => Promise<JsonObject | undefined>;

export class KeyringAuth {
  private readonly file: string;
  private readonly store: (scope: string) => SecretStore;

  constructor(file: string, store: (scope: string) => SecretStore = systemKeyring) {
    this.file = file;
    this.store = store;
  }

  private async locked<T>(work: (tx: Transaction) => Promise<T>): Promise<T> {
    await mkdir(dirname(this.file), { recursive: true, mode: 0o700 });
    const file = join(await realpath(dirname(this.file)), basename(this.file));
    const storeFor = (name: string) => this.store(file + "\0" + name);
    return withKeyringCleanup(
      file,
      storeFor,
      async ({ slot, id }) => {
        const current = document(await readPrivateFile(file));
        return Object.hasOwn(current, slot) && jsonObjectOf(current[slot])?.keyring === id;
      },
      async (stage, held) => {
        const original = await readPrivateFile(file);
        return work({ file, original, index: document(original), storeFor, held, stage });
      },
      file,
    );
  }

  async migrate(): Promise<void> {
    await this.locked(async (tx) => {
      const legacy = await legacyCredentials(dirname(tx.file), tx.original);
      if (legacy && tx.original !== undefined) await verifyPreviousImport(tx, legacy.entries);
      const all = new Map([...(legacy?.entries ?? []), ...Object.entries(tx.index)]);
      let changed = false;
      for (const [name, raw] of all) {
        if (reference(raw)) continue;
        const value = jsonObjectOf(raw);
        if (!value || name === "__proto__" || !name || Object.hasOwn(value, "keyring"))
          throw new Error("Invalid auth.json entry. Migration stopped.");
        const id = randomUUID();
        await tx.stage({ slot: name, id });
        await tx.storeFor(name).write(id, JSON.stringify(value));
        tx.index[name] = metadata(value, id);
        changed = true;
      }
      if (changed) {
        await legacy?.prepare(tx.index, tx.held);
        await publish(tx);
      }
      await legacy?.finish(tx.held);
    });
  }

  async list(): Promise<JsonObject> {
    const index = document(await readPrivateFile(this.file));
    for (const name of Object.keys(index)) entryOf(index, name);
    return index;
  }

  async read(name: string): Promise<JsonObject | undefined> {
    let entry = entryOf(await this.list(), name);
    if (!entry) return undefined;
    const file = join(await realpath(dirname(this.file)), basename(this.file));
    const store = this.store(file + "\0" + name);
    for (let attempt = 0; attempt < 3; attempt++) {
      const value = await readItem(store, entry.keyring);
      const latest = entryOf(await this.list(), name);
      if (!latest) return undefined;
      if (latest.keyring === entry.keyring) return value;
      entry = latest;
    }
    throw new Error("Credential changed repeatedly. Please retry.");
  }

  async modify(name: string, update: Update): Promise<JsonObject | undefined> {
    if (!name || name === "__proto__") throw new Error("Invalid credential name.");
    return this.locked(async (tx) => {
      const entry = entryOf(tx.index, name);
      const store = tx.storeFor(name);
      const current = entry ? await readItem(store, entry.keyring) : undefined;
      const next = await update(current);
      if (next === undefined) return current;
      const id = randomUUID();
      await tx.stage({ slot: name, id });
      await store.write(id, JSON.stringify(next));
      if (entry) await tx.stage({ slot: name, id: entry.keyring });
      tx.index[name] = metadata(next, id);
      await publish(tx);
      return next;
    });
  }

  async delete(name: string): Promise<void> {
    await this.locked(async (tx) => {
      const entry = entryOf(tx.index, name);
      if (!entry) return;
      await tx.stage({ slot: name, id: entry.keyring });
      delete tx.index[name];
      await publish(tx);
    });
  }
}
