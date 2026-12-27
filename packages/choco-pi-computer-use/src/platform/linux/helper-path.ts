import os from "node:os";
import path from "node:path";
import { piAgentDir } from "@choco-pi/shared/pi-paths";

export const LINUX_HELPER_APP_ID = "dev.choco-pi.computer-use";
export const GNOME_EXTENSION_UUID = "computer-use@choco-pi.dev";

export function linuxHelperPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const override = env.PI_COMPUTER_USE_LINUX_HELPER_PATH?.trim();
  if (override) return override;
  return path.join(piAgentDir(env, home), "helpers", "pi-computer-use", "linux-bridge");
}

export function linuxHelperSourceHashPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  return path.join(path.dirname(linuxHelperPath(env, home)), "source.sha256");
}

export function defaultLinuxHelperSocketPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const runtimeDir = env.XDG_RUNTIME_DIR?.trim();
  if (runtimeDir) return path.join(runtimeDir, "choco-pi-computer-use", "bridge.sock");
  return path.join(piAgentDir(env, home), "cache", "pi-computer-use", "bridge.sock");
}

export function linuxHelperSocketPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const override = env.PI_CU_SOCKET_PATH?.trim();
  if (override) return override;
  return defaultLinuxHelperSocketPath(env, home);
}

function nonEmptyEnv(
  env: Readonly<Record<string, string | undefined>>,
  key: string,
): string | undefined {
  const value = env[key]?.trim();
  return value && value.length > 0 ? value : undefined;
}

export function linuxPortalTokenPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const stateHome = nonEmptyEnv(env, "XDG_STATE_HOME") ?? path.join(home, ".local", "state");
  return path.join(stateHome, "choco-pi", "computer-use-portal-token.json");
}

export function linuxDesktopEntryPath(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const dataHome = nonEmptyEnv(env, "XDG_DATA_HOME") ?? path.join(home, ".local", "share");
  return path.join(dataHome, "applications", `${LINUX_HELPER_APP_ID}.desktop`);
}

export function linuxGnomeExtensionDir(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): string {
  const dataHome = nonEmptyEnv(env, "XDG_DATA_HOME") ?? path.join(home, ".local", "share");
  return path.join(dataHome, "gnome-shell", "extensions", GNOME_EXTENSION_UUID);
}
