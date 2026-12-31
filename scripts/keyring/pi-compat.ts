import type { CredentialStore } from "@earendil-works/pi-ai";
import { resolve } from "node:path";
import { getAgentDir, VERSION } from "@earendil-works/pi-coding-agent";
import { isRuntimeRecord, isString, type RuntimeValue } from "@choco-pi/shared/runtime-values";
import {
  AuthStorage,
  FileAuthStorageBackend,
  ReadOnlyAuthStorage,
} from "../../node_modules/@earendil-works/pi-coding-agent/dist/core/auth-storage.js";
export { getAgentDir, AuthStorage, FileAuthStorageBackend, ReadOnlyAuthStorage };
export { applyAgentDirArg } from "../../node_modules/@earendil-works/pi-coding-agent/dist/cli/agent-dir-arg.js";
export {
  clearConfigValueCacheEntry,
  resolveConfigValue,
} from "../../node_modules/@earendil-works/pi-coding-agent/dist/core/resolve-config-value.js";

export function requireProfile(reader: RuntimeValue, file: string): void {
  if (!isRuntimeRecord(reader) || !isString(reader.authPath) || resolve(reader.authPath) !== file)
    throw new Error("Unexpected read-only credential profile.");
}

export function checkPiStorage(version = VERSION): void {
  if (version !== "1.11.0")
    throw new Error(
      "Unverified Pi credential storage version. Update choco-pi before using this Pi version.",
    );
  const path = resolve(getAgentDir(), "auth.json");
  requireProfile(new ReadOnlyAuthStorage(path), path);
  requireProfile(new FileAuthStorageBackend(path), path);
  for (const [target, names] of [
    [AuthStorage, ["create"]],
    [ReadOnlyAuthStorage.prototype, ["read", "list"]],
    [FileAuthStorageBackend.prototype, ["withLock", "withLockAsync"]],
  ] as const) {
    for (const name of names) {
      const member = Object.getOwnPropertyDescriptor(target, name);
      if (!member?.writable || !(member.value instanceof Function))
        throw new Error("Unsupported Pi credential storage interface.");
    }
  }
}

export async function startPi(): Promise<void> {
  await import("../../node_modules/@earendil-works/pi-coding-agent/dist/cli.js");
}

export function connectCredentialStores(
  file: string,
  store: CredentialStore,
  readOnly: CredentialStore,
): void {
  const factory: { create(path?: string): CredentialStore } = AuthStorage;
  factory.create = (path = file) => {
    if (resolve(path) !== file) throw new Error("Unexpected credential profile.");
    return store;
  };
  ReadOnlyAuthStorage.prototype.read = async function (provider, options) {
    requireProfile(this, file);
    return readOnly.read(provider, options);
  };
  ReadOnlyAuthStorage.prototype.list = async function (options) {
    requireProfile(this, file);
    return readOnly.list(options);
  };
}
