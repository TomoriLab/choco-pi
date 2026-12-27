import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const PACKAGE_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const LINUX_SOURCE_HASH_SCHEME = "choco-pi-linux-helper-source-v1";
const SKIPPED_DIRS = new Set(["target", ".git"]);

export type LinuxHelperArch = "arm64" | "x64";

async function collectFiles(dir: string, rootDir: string): Promise<string[]> {
  const entries = await fs.readdir(dir, { withFileTypes: true }).catch(() => []);
  const nested = await Promise.all(
    entries.map(async (entry): Promise<string[]> => {
      const fullPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        return SKIPPED_DIRS.has(entry.name) ? [] : collectFiles(fullPath, rootDir);
      }
      if (!entry.isFile()) return [];
      return [path.relative(rootDir, fullPath).split(path.sep).join("/")];
    }),
  );
  return nested.flat();
}

export async function linuxHelperSourceFiles(
  packageRoot: string = PACKAGE_ROOT,
): Promise<string[]> {
  const nativeRoot = path.join(packageRoot, "native", "linux");
  const candidates = [
    "native/linux/Cargo.toml",
    "native/linux/Cargo.lock",
    ...(await collectFiles(path.join(nativeRoot, "src"), packageRoot)),
    ...(await collectFiles(path.join(nativeRoot, "assets"), packageRoot)),
  ];
  const existing: string[] = [];
  for (const relativePath of [...new Set(candidates)].sort()) {
    const stat = await fs.stat(path.join(packageRoot, relativePath)).catch(() => undefined);
    if (stat?.isFile()) existing.push(relativePath);
  }
  return existing;
}

export async function linuxHelperSourceHash(
  arch: LinuxHelperArch,
  packageRoot: string = PACKAGE_ROOT,
): Promise<string> {
  const files = await linuxHelperSourceFiles(packageRoot);
  const hash = createHash("sha256");
  hash.update(`${LINUX_SOURCE_HASH_SCHEME}\n${arch}\n`);
  for (const relativePath of files) {
    const contents = await fs.readFile(path.join(packageRoot, relativePath));
    hash.update(`${relativePath}\n${contents.length}\n`);
    hash.update(contents);
    hash.update("\n");
  }
  return hash.digest("hex");
}
