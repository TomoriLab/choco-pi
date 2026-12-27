import { execFile as execFileCallback } from "node:child_process";
import { createHash } from "node:crypto";
import { access, chmod, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execFile = promisify(execFileCallback);

export const linuxFixtureApps = {
  target: { appId: "dev.choco_pi.FocusFixture", title: "CU Fixture Target" },
  holder: { appId: "dev.choco_pi.FocusHolder", title: "CU Focus Holder" },
} as const;

export interface LinuxFixtureBuild {
  hash: string;
  dir: string;
  binary: string;
}

const sourcePath = fileURLToPath(new URL("./fixture_app.c", import.meta.url));

async function exists(filePath: string): Promise<boolean> {
  try {
    await access(filePath);
    return true;
  } catch {
    return false;
  }
}

async function pkgConfigFlags(flag: "--cflags" | "--libs"): Promise<string[]> {
  const { stdout } = await execFile("pkg-config", [flag, "gtk4"], { encoding: "utf8" });
  return stdout
    .trim()
    .split(/\s+/)
    .filter((token) => token.length > 0);
}

export async function buildLinuxFixture(outDir: string): Promise<LinuxFixtureBuild> {
  const source = await readFile(sourcePath);
  const hash = createHash("sha256").update(source).digest("hex").slice(0, 16);
  const dir = join(outDir, hash);
  const binary = join(dir, "linux-fixture");
  if (await exists(join(dir, ".complete"))) {
    return { hash, dir, binary };
  }
  await rm(dir, { recursive: true, force: true });
  await mkdir(dir, { recursive: true });
  const [cflags, libs] = await Promise.all([pkgConfigFlags("--cflags"), pkgConfigFlags("--libs")]);
  const compiler = process.env.CC ?? "cc";
  await execFile(compiler, ["-O2", ...cflags, sourcePath, "-o", binary, ...libs], {
    encoding: "utf8",
  });
  await chmod(binary, 0o755);
  await writeFile(join(dir, ".complete"), `${hash}\n`, "utf8");
  return { hash, dir, binary };
}
