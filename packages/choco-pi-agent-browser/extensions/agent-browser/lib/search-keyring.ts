import { lstat, mkdir, realpath } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { systemKeyring, type SecretStore } from "@choco-pi/shared/keyring";
import { errorCode } from "@choco-pi/shared/value-guards";
import {
  CONFIG_RELATIVE_PATH,
  WEB_SEARCH_PROVIDERS,
  getWebSearchProviderConfigKey,
  type ConfigLayerScope,
} from "./config-policy.ts";

async function projectDirectory(path: string, create: boolean): Promise<string> {
  const root = resolve(path, ...CONFIG_RELATIVE_PATH.map(() => ".."));
  if (create) await mkdir(root, { recursive: true, mode: 0o700 });
  let directory = await realpath(root);
  for (const segment of CONFIG_RELATIVE_PATH.slice(0, -1)) {
    directory = join(directory, segment);
    if (create) await mkdir(directory, { recursive: true, mode: 0o700 });
    if (!(await lstat(directory)).isDirectory())
      throw new Error("A keyring-backed search configuration cannot use a redirected path.");
  }
  return directory;
}

export async function searchConfigPath(
  path: string,
  scope: ConfigLayerScope,
  create = false,
): Promise<string> {
  if (process.platform !== "linux") throw new Error("This search key requires the Linux keyring.");
  if (scope !== "project" && create) await mkdir(dirname(path), { recursive: true, mode: 0o700 });
  const directory =
    scope === "project" ? await projectDirectory(path, create) : await realpath(dirname(path));
  const file = join(directory, basename(path));
  try {
    const info = await lstat(file);
    if (!info.isFile() || info.nlink !== 1 || info.uid !== process.getuid?.())
      throw new Error(
        "The search keyring requires a regular configuration owned by this user without links.",
      );
  } catch (error) {
    if (errorCode(error) !== "ENOENT") throw error;
  }
  return file;
}

export function searchKeyring(
  file: string,
  field: string,
  open: typeof systemKeyring = systemKeyring,
): SecretStore {
  if (!WEB_SEARCH_PROVIDERS.some((provider) => getWebSearchProviderConfigKey(provider) === field))
    throw new Error("Invalid browser search keyring field.");
  return open(`${file}\0webSearch.${field}`);
}
