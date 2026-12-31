import { createHash } from "node:crypto";
import { constants } from "node:fs";
import { lstat, open, realpath } from "node:fs/promises";
import { dirname, join } from "node:path";
import { errorCode } from "@choco-pi/shared/value-guards";

export type ConfigOptions = { project?: boolean };
export type ConfigRoot = { root: string; ledger: string; project: boolean };
export type Snapshot = { file: string; content: string; inode: bigint; changed: bigint };
export type FileName = "models.json" | "mcp.json";

export function fingerprint(value: string): string {
  return createHash("sha256").update(value).digest("hex");
}

export async function checkDirectory(dir: string, privateDir = false): Promise<void> {
  const stat = await lstat(dir);
  if (
    !stat.isDirectory() ||
    stat.uid !== process.getuid?.() ||
    (privateDir && (stat.mode & 0o077) !== 0) ||
    (await realpath(dir)) !== dir
  )
    throw new Error("Keyring migration requires a user-owned directory without redirection.");
}

export async function configRoot(
  agentDir: string,
  options: ConfigOptions,
): Promise<ConfigRoot | undefined> {
  try {
    const parent = await realpath(agentDir);
    await checkDirectory(parent);
    const project = options.project === true;
    const root = project ? join(await realpath(process.cwd()), ".pi") : parent;
    if (project) await checkDirectory(root);
    return { root, ledger: join(parent, ".keyring-config-" + fingerprint(root)), project };
  } catch (error) {
    if (errorCode(error) === "ENOENT") return undefined;
    throw new Error(
      "Cannot open this credential configuration directory. Check ownership and symbolic links.",
    );
  }
}

export async function snapshot(file: string, strict = true): Promise<Snapshot | undefined> {
  await checkDirectory(dirname(file));
  let info;
  try {
    info = await lstat(file, { bigint: true });
  } catch (error) {
    if (errorCode(error) === "ENOENT") return undefined;
    throw error;
  }
  if (!info.isFile() || info.nlink !== 1n || Number(info.uid) !== process.getuid?.()) {
    if (strict) throw new Error("Unsafe credential file.");
    return undefined;
  }
  const handle = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const opened = await handle.stat({ bigint: true });
    if (info.ino !== opened.ino || info.dev !== opened.dev || info.ctimeNs !== opened.ctimeNs)
      throw new Error("Configuration changed.");
    return { file, content: await handle.readFile("utf8"), inode: info.ino, changed: info.ctimeNs };
  } finally {
    await handle.close();
  }
}
