import { resolve } from "node:path";
import type {
  AuthOperationOptions,
  Credential,
  CredentialInfo,
  CredentialStore,
} from "@earendil-works/pi-ai";
import { compile, map, num, obj, oneOf, opt, str, union } from "@earendil-works/pi-schema";
import { jsonObjectOf, parseJsonValue, type JsonObject } from "@choco-pi/shared/json";
import { KeyringUnavailable } from "@choco-pi/shared/keyring";
import { KeyringAuth } from "@choco-pi/shared/keyring-auth";
import {
  clearConfigValueCacheEntry,
  resolveConfigValue,
  connectCredentialStores,
  checkPiStorage,
} from "./pi-compat.ts";

const isCredential = compile(
  union([
    obj({ type: oneOf(["api_key"]), key: opt(str()), env: opt(map(str())) }, { open: true }),
    obj({ type: oneOf(["oauth"]), access: str(), refresh: str(), expires: num() }, { open: true }),
  ]),
).check;

function credential(value: JsonObject | undefined): Credential | undefined {
  if (value === undefined) return undefined;
  if (!isCredential(value)) throw new Error("Invalid provider credential in the system keyring.");
  return value;
}

export class ProviderCredentials implements CredentialStore {
  private readonly auth: KeyringAuth;
  private readonly readOnly: boolean;
  private readonly listing: boolean;
  private warned = false;

  constructor(auth: KeyringAuth, readOnly = false, listing = false) {
    this.auth = auth;
    this.readOnly = readOnly;
    this.listing = listing;
  }

  async list(options?: AuthOperationOptions): Promise<CredentialInfo[]> {
    options?.signal?.throwIfAborted();
    const index = await this.auth.list();
    options?.signal?.throwIfAborted();
    const entries: CredentialInfo[] = [];
    for (const [providerId, item] of Object.entries(index)) {
      const type = jsonObjectOf(item)?.type;
      if (type === "api_key" || type === "oauth") entries.push({ providerId, type });
    }
    return entries;
  }

  private async lookup(
    provider: string,
    options?: AuthOperationOptions,
  ): Promise<Credential | undefined> {
    try {
      return credential(await this.auth.read(provider));
    } catch (error) {
      if (!this.listing || !(error instanceof KeyringUnavailable)) throw error;
      options?.signal?.throwIfAborted();
      if (!this.warned)
        console.error("Some models may be unavailable. Unlock the system keyring and retry.");
      this.warned = true;
      return undefined;
    }
  }

  async read(provider: string, options?: AuthOperationOptions): Promise<Credential | undefined> {
    options?.signal?.throwIfAborted();
    const value = await this.lookup(provider, options);
    options?.signal?.throwIfAborted();
    if (value?.type !== "api_key" || !value.key) return value;
    if (this.readOnly && value.key.startsWith("!")) return value;
    return { ...value, key: resolveConfigValue(value.key, value.env) };
  }

  async modify(
    provider: string,
    fn: Parameters<CredentialStore["modify"]>[1],
    options?: AuthOperationOptions,
  ): Promise<Credential | undefined> {
    if (this.readOnly) throw new Error("Read-only credential store.");
    options?.signal?.throwIfAborted();
    const result = await this.auth.modify(provider, async (current) => {
      options?.signal?.throwIfAborted();
      const value = await fn(credential(current));
      if (value === undefined) return undefined;
      const parsed = jsonObjectOf(parseJsonValue(JSON.stringify(value)));
      if (!parsed || !isCredential(parsed)) throw new Error("Invalid provider credential.");
      return parsed;
    });
    const saved = credential(result);
    if (saved?.type === "api_key" && saved.key) clearConfigValueCacheEntry(saved.key);
    return saved;
  }

  async delete(provider: string, options?: AuthOperationOptions): Promise<void> {
    if (this.readOnly) throw new Error("Read-only credential store.");
    options?.signal?.throwIfAborted();
    await this.auth.delete(provider);
  }
}

export async function installProviderKeyring(
  agentDir: string,
  createStore?: ConstructorParameters<typeof KeyringAuth>[1],
  listing = false,
): Promise<void> {
  checkPiStorage();
  const file = resolve(agentDir, "auth.json");
  const auth = new KeyringAuth(file, createStore);
  await auth.migrate();
  connectCredentialStores(
    file,
    new ProviderCredentials(auth, false, listing),
    new ProviderCredentials(auth, true),
  );
}
