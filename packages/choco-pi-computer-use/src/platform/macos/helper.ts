import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isString, type JsonObject } from "../../json.ts";
import { toBoolean, toFiniteNumber, toOptionalString } from "../coerce.ts";
import { runProcess } from "../run-process.ts";
import type { PlatformDiagnostics } from "../types.ts";
import {
  HELPER_PROTOCOL_VERSION,
  HelperAbortedError,
  HelperCommandError,
  HelperTransportError,
  parseExtendedDeliveryCapability,
  parseOffSpaceCapability,
  toStartedAt,
  UdsHelperClient,
  type HelperInterruptedResponse,
  type UdsHelperDriver,
} from "../uds-helper-client.ts";
import { resolveMacosHelperAppPath } from "./helper-path.ts";

export {
  HELPER_PROTOCOL_VERSION,
  HelperAbortedError,
  HelperCommandError,
  HelperTransportError,
  type HelperInterruptedResponse,
};

const COMMAND_TIMEOUT_MS = 15_000;
const HELPER_SETUP_TIMEOUT_MS = 180_000;

export const HELPER_BUNDLE_ID = "com.injaneity.pi-computer-use";
export const HELPER_APP_PATH = resolveMacosHelperAppPath();
const HELPER_APP_EXECUTABLE_PATH = path.join(HELPER_APP_PATH, "Contents", "MacOS", "bridge");
const DEFAULT_HELPER_SOCKET_PATH = path.join(
  os.homedir(),
  "Library",
  "Caches",
  "pi-computer-use",
  "bridge.sock",
);
export const HELPER_SOCKET_PATH = process.env.PI_CU_SOCKET_PATH ?? DEFAULT_HELPER_SOCKET_PATH;
const usingExternalHelperSocket = HELPER_SOCKET_PATH !== DEFAULT_HELPER_SOCKET_PATH;

const PACKAGE_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const SETUP_HELPER_SCRIPT = path.join(PACKAGE_ROOT, "scripts", "setup-helper.ts");

function parseMacosDiagnostics(result: JsonObject): PlatformDiagnostics {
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
    os: toOptionalString(result.macOS),
    arch: toOptionalString(result.arch),
    accessibility: toBoolean(result.accessibility),
    screenRecording: toBoolean(result.screenRecording),
    extendedDelivery: parseExtendedDeliveryCapability(result.extendedDelivery),
    offSpace: parseOffSpaceCapability(result.offSpace),
  };
}

const macosDriver: UdsHelperDriver = {
  label: "pi-computer-use",
  helperLocation: HELPER_APP_PATH,
  executablePath: HELPER_APP_EXECUTABLE_PATH,
  socketPath: HELPER_SOCKET_PATH,
  usingExternalSocket: usingExternalHelperSocket,
  setupScriptPath: SETUP_HELPER_SCRIPT,
  setupArgs: ["--runtime"],
  setupTimeoutMs: HELPER_SETUP_TIMEOUT_MS,
  async launchDaemon(socketPath: string, signal?: AbortSignal): Promise<void> {
    await runProcess(
      "open",
      ["-n", "-g", HELPER_APP_PATH, "--args", "serve", "--socket", socketPath],
      COMMAND_TIMEOUT_MS,
      signal,
    );
  },
  parseDiagnostics: parseMacosDiagnostics,
};

export class MacosHelperClient extends UdsHelperClient {
  constructor() {
    super(macosDriver);
  }
}

export const macosHelper = new MacosHelperClient();
