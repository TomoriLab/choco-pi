import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isJsonObject, isString, type JsonField, type JsonObject } from "../../json.ts";
import { toBoolean, toFiniteNumber, toOptionalString } from "../coerce.ts";
import { isExecutable, runProcess } from "../run-process.ts";
import type { PlatformDiagnostics, PlatformPortalDiagnostics } from "../types.ts";
import {
  HELPER_PROTOCOL_VERSION,
  parseExtendedDeliveryCapability,
  parseOffSpaceCapability,
  toStartedAt,
  UdsHelperClient,
  type UdsHelperDriver,
} from "../uds-helper-client.ts";
import {
  defaultLinuxHelperSocketPath,
  linuxHelperPath,
  linuxHelperSocketPath,
  linuxPortalTokenPath,
} from "./helper-path.ts";

export { linuxHelperPath, linuxHelperSocketPath };

export const LINUX_HELPER_PROTOCOL_VERSION = HELPER_PROTOCOL_VERSION;
export const LINUX_HELPER_EXECUTABLE_PATH = linuxHelperPath();
export const LINUX_HELPER_SOCKET_PATH = linuxHelperSocketPath();
const usingExternalLinuxSocket = LINUX_HELPER_SOCKET_PATH !== defaultLinuxHelperSocketPath();

const PACKAGE_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const SETUP_HELPER_SCRIPT = path.join(PACKAGE_ROOT, "scripts", "setup-helper.ts");
const LINUX_HELPER_SETUP_TIMEOUT_MS = 600_000;

export async function hasLinuxHelperExecutable(
  env: Readonly<Record<string, string | undefined>> = process.env,
  home: string = os.homedir(),
): Promise<boolean> {
  return isExecutable(linuxHelperPath(env, home));
}

function parseDisplayServer(value: JsonField): PlatformDiagnostics["displayServer"] {
  return value === "wayland" || value === "x11" || value === "virtual" ? value : undefined;
}

function parseGnomeExtension(value: JsonField): PlatformDiagnostics["gnomeExtension"] {
  return value === "enabled" ||
    value === "disabled" ||
    value === "not_installed" ||
    value === "not_applicable"
    ? value
    : undefined;
}

function parseSessionMode(value: JsonField): PlatformDiagnostics["sessionMode"] {
  return value === "live" || value === "virtual_output" || value === "virtual_compositor"
    ? value
    : undefined;
}

function parsePortalDiagnostics(value: JsonField): PlatformPortalDiagnostics | undefined {
  if (!isJsonObject(value)) return undefined;
  return {
    remoteDesktop: toBoolean(value.remoteDesktop),
    screenCast: toBoolean(value.screenCast),
    eis: toBoolean(value.eis),
    eiText: toBoolean(value.eiText),
    persistMode: Math.trunc(toFiniteNumber(value.persistMode, 0)),
    restoreWarning: toOptionalString(value.restoreWarning),
    appId: toOptionalString(value.appId),
    attributionMethod: toOptionalString(value.attributionMethod),
  };
}

function parseLinuxDiagnostics(result: JsonObject): PlatformDiagnostics {
  return {
    protocolVersion: Math.trunc(toFiniteNumber(result.protocolVersion, 0)),
    architectureVersion: Math.trunc(toFiniteNumber(result.architectureVersion, 0)),
    invariants: Array.isArray(result.invariants) ? result.invariants.filter(isString) : [],
    pid: Math.trunc(toFiniteNumber(result.pid, 0)),
    parentPid: Math.trunc(toFiniteNumber(result.parentPid, 0)) || undefined,
    parentAppName: toOptionalString(result.parentAppName),
    parentBundleId: toOptionalString(result.parentBundleId),
    parentPath: toOptionalString(result.parentPath),
    executablePath: toOptionalString(result.executablePath),
    startedAt: toStartedAt(result.startedAt),
    os: toOptionalString(result.os ?? result.linux),
    arch: toOptionalString(result.arch),
    accessibility: toBoolean(result.accessibility),
    screenRecording: toBoolean(result.screenRecording),
    remoteDesktop: result.remoteDesktop === undefined ? undefined : toBoolean(result.remoteDesktop),
    displayServer: parseDisplayServer(result.displayServer),
    compositor: toOptionalString(result.compositor),
    portal: parsePortalDiagnostics(result.portal),
    gnomeExtension: parseGnomeExtension(result.gnomeExtension),
    virtualInputOptIn:
      result.virtualInputOptIn === undefined ? undefined : toBoolean(result.virtualInputOptIn),
    sessionMode: parseSessionMode(result.sessionMode),
    extendedDelivery: parseExtendedDeliveryCapability(result.extendedDelivery),
    offSpace: parseOffSpaceCapability(result.offSpace),
  };
}

async function hasUserSystemd(signal?: AbortSignal): Promise<boolean> {
  try {
    await runProcess("systemd-run", ["--user", "--version"], 2_000, signal);
    return true;
  } catch {
    return false;
  }
}

function spawnDetached(command: string, args: string[], env: NodeJS.ProcessEnv): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    const child = spawn(command, args, { detached: true, stdio: "ignore", env });
    child.once("error", reject);
    child.once("spawn", () => {
      child.unref();
      resolve();
    });
  });
}

async function launchLinuxDaemon(socketPath: string, signal?: AbortSignal): Promise<void> {
  const helperBin = linuxHelperPath();
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    CHOCO_PI_PORTAL_TOKEN_PATH: linuxPortalTokenPath(),
  };
  const helperArgs = ["serve", "--socket", socketPath];
  if (await hasUserSystemd(signal)) {
    const shortId = randomUUID().replaceAll("-", "").slice(0, 12);
    const unit = `app-dev.choco\\x2dpi.computer\\x2duse-${shortId}.scope`;
    try {
      await spawnDetached(
        "systemd-run",
        ["--user", "--scope", "--quiet", `--unit=${unit}`, "--", helperBin, ...helperArgs],
        env,
      );
      return;
    } catch {}
  }
  await spawnDetached(helperBin, helperArgs, env);
}

const linuxDriver: UdsHelperDriver = {
  label: "Linux pi-computer-use",
  helperLocation: LINUX_HELPER_EXECUTABLE_PATH,
  executablePath: LINUX_HELPER_EXECUTABLE_PATH,
  socketPath: LINUX_HELPER_SOCKET_PATH,
  usingExternalSocket: usingExternalLinuxSocket,
  setupScriptPath: SETUP_HELPER_SCRIPT,
  setupArgs: ["--platform", "linux", "--runtime"],
  setupTimeoutMs: LINUX_HELPER_SETUP_TIMEOUT_MS,
  setupEnv: () => ({ PI_COMPUTER_USE_LINUX_HELPER_PATH: linuxHelperPath() }),
  launchDaemon: launchLinuxDaemon,
  parseDiagnostics: parseLinuxDiagnostics,
};

export class LinuxHelperClient extends UdsHelperClient {
  constructor() {
    super(linuxDriver);
  }
}

export const linuxHelper = new LinuxHelperClient();
