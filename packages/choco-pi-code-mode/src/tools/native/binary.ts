import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

interface ToolDirectoryMap {
  [toolName: string]: string | undefined;
}

const TOOL_DIRS: ToolDirectoryMap = {
  apply_patch: "apply-patch",
  exec_bridge: "exec",
  view_image: "view-image",
  web_run: "web-run",
};

export const CODE_MODE_TOOLS_ROOT_DIR = dirname(dirname(fileURLToPath(import.meta.url)));

export const CUSTOM_RUST_BINARIES_DIR_ENV = "CHOCO_PI_RUST_BINARIES_DIR";

export function formatMissingBundledBinaryError(
  toolName: string,
  platform: NodeJS.Platform = process.platform,
  arch: string = process.arch,
): string {
  const base = `${toolName} binary is not bundled for ${platform}-${arch}`;
  if (platform !== "linux") return base;
  return `${base}. Build the native helpers locally, set \`tools.customRustBinariesDir\` in \`<agentDir>/settings.json\` → \`chocoPi.codex\` (or \`${CUSTOM_RUST_BINARIES_DIR_ENV}\`), then run \`/reload\``;
}

function resolveCustomBinariesDir(
  customDir: string | undefined,
  env: Readonly<Record<string, string | undefined>>,
): string | undefined {
  const trimmed = customDir?.trim();
  if (trimmed !== undefined && trimmed !== "") return trimmed;
  const fromEnv = env[CUSTOM_RUST_BINARIES_DIR_ENV]?.trim();
  return fromEnv !== undefined && fromEnv !== "" ? fromEnv : undefined;
}

export function getBundledToolBinaryPath(
  toolName: string,
  target: { platform?: NodeJS.Platform; arch?: string } = {},
  customDir?: string,
  toolsRootDir: string = CODE_MODE_TOOLS_ROOT_DIR,
  env: Readonly<Record<string, string | undefined>> = process.env,
): string | undefined {
  const toolDir = TOOL_DIRS[toolName] ?? toolName;
  const platform = target.platform ?? process.platform;
  const arch = target.arch ?? process.arch;
  const exe = platform === "win32" ? `${toolName}.exe` : toolName;
  const custom = resolveCustomBinariesDir(customDir, env);
  if (custom) {
    const customBinary = join(custom, exe);
    if (existsSync(customBinary)) return customBinary;
    const customTreeBinary = join(custom, toolDir, "bin", `${platform}-${arch}`, exe);
    if (existsSync(customTreeBinary)) return customTreeBinary;
  }
  const binary = join(toolsRootDir, toolDir, "bin", `${platform}-${arch}`, exe);
  return existsSync(binary) ? binary : undefined;
}
