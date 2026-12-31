import type { ExtensionContext } from "@earendil-works/pi-coding-agent";
import { getComputerUseConfig } from "../../config.ts";
import { isJsonObject, jsonObjectOf, type JsonField, type JsonObject } from "../../json.ts";
import {
  ensurePermissions,
  type PermissionKind,
  type PermissionStatus,
} from "../../permissions.ts";
import { assertPlatformArchitecture } from "../architecture.ts";
import { toBoolean, toFiniteNumber, toOptionalString } from "../coerce.ts";
import type { PlatformDiagnostics, PlatformReadyState } from "../types.ts";
import { LINUX_HELPER_EXECUTABLE_PATH, linuxHelper } from "./helper.ts";

const LINUX_GRANT_INSTRUCTIONS =
  "Enable AT-SPI2 accessibility and approve the XDG Desktop Portal RemoteDesktop/ScreenCast prompt for dev.choco-pi.computer-use.";

const linuxAccessibilityOnlyKinds = [
  { kind: "accessibility" as const, openOption: "Open Accessibility Settings (missing)" },
];

const portalOption = "Request ScreenCast and RemoteDesktop access";
const linuxAllPermissionKinds = [
  ...linuxAccessibilityOnlyKinds,
  { kind: "screenRecording" as const, openOption: portalOption },
  { kind: "remoteDesktop" as const, openOption: portalOption },
];

function parseGnomeExtensionStatus(
  value: JsonField,
): PermissionStatus["gnomeExtension"] | undefined {
  return value === "enabled" ||
    value === "disabled" ||
    value === "not_installed" ||
    value === "not_applicable"
    ? value
    : undefined;
}

function parsePermissionSource(rawSource: JsonObject | undefined): PermissionStatus["source"] {
  if (!rawSource) return undefined;
  return {
    attribution: rawSource.attribution === "helper-app" ? "helper-app" : "caller",
    attributionMethod: toOptionalString(rawSource.attributionMethod),
    appId: toOptionalString(rawSource.appId),
    pid: Math.trunc(toFiniteNumber(rawSource.pid, 0)) || undefined,
    parentPid: Math.trunc(toFiniteNumber(rawSource.parentPid, 0)) || undefined,
    executablePath: toOptionalString(rawSource.executablePath),
    parentPath: toOptionalString(rawSource.parentPath),
    parentBundleId: toOptionalString(rawSource.parentBundleId),
    os: toOptionalString(rawSource.os ?? rawSource.linux),
  };
}

function permissionSummary(status: PermissionStatus): string {
  const lines = [
    `Accessibility (AT-SPI2): ${status.accessibility ? "granted" : "missing"}`,
    `Screen Capture (ScreenCast/PipeWire): ${status.screenRecording ? "granted" : "missing"}`,
    `Input Control (RemoteDesktop/EIS): ${status.remoteDesktop ? "granted" : "missing"}`,
  ];
  if (status.gnomeExtension && status.gnomeExtension !== "not_applicable") {
    lines.push(`GNOME Shell extension: ${status.gnomeExtension}`);
  }
  return lines.join("; ");
}

function linuxPermissionPrompt(
  status: PermissionStatus,
  helperPath: string,
  hint?: string,
): string {
  return [
    "pi-computer-use needs Linux desktop permissions for its helper daemon.",
    permissionSummary(status),
    "",
    `Helper: ${helperPath}`,
    hint,
    "",
    "Approve the desktop portal prompt or open your desktop environment permission settings, then choose Recheck.",
  ]
    .filter(Boolean)
    .join("\n");
}

function linuxMissingMessage(kinds: PermissionKind[]): string {
  return `Still missing: ${kinds.join(", ")}. ${LINUX_GRANT_INSTRUCTIONS}`;
}

function linuxPermissionFields(): JsonObject {
  const config = getComputerUseConfig();
  return {
    waylandVirtualInput: config.wayland_virtual_input,
    sessionMode: config.linux_session_mode,
    virtualCompositor: config.virtual_compositor,
  };
}

async function registerLinuxPermissions(signal?: AbortSignal): Promise<void> {
  await linuxHelper.command("registerPermissions", linuxPermissionFields(), {
    signal,
    timeoutMs: 60_000,
  });
}

async function checkLinuxPermissions(signal?: AbortSignal): Promise<PermissionStatus> {
  const result = jsonObjectOf(
    await linuxHelper.command("checkPermissions", linuxPermissionFields(), {
      signal,
      timeoutMs: 55_000,
    }),
  );
  return {
    accessibility: toBoolean(result?.accessibility),
    screenRecording: toBoolean(result?.screenRecordingCapturable ?? result?.screenRecording),
    remoteDesktop: toBoolean(result?.remoteDesktop),
    portalRestoreAvailable: result?.portalRestoreAvailable === true,
    screenRecordingPreflight: toBoolean(result?.screenRecordingPreflight),
    gnomeExtension: parseGnomeExtensionStatus(result?.gnomeExtension),
    source: parsePermissionSource(jsonObjectOf(result?.source)),
  };
}

function permissionHintFor(
  status: PermissionStatus,
  diagnostics: PlatformDiagnostics,
): string | undefined {
  const hints: string[] = [];
  if (diagnostics.portal?.restoreWarning) hints.push(diagnostics.portal.restoreWarning);
  if (status.source?.attribution === "caller") {
    hints.push(
      "Portal app_id attribution is not bound to dev.choco-pi.computer-use (systemd user scope unavailable); persistent grants may not appear under the app name in DE settings.",
    );
  }
  if (status.gnomeExtension === "not_installed" || status.gnomeExtension === "disabled") {
    hints.push(
      "Optional GNOME Shell window-targeting extension is not active. Run `/computer-use gnome-extension install` for full window geometry and focus restore on GNOME Wayland.",
    );
  }
  if (
    diagnostics.displayServer === "wayland" &&
    diagnostics.portal &&
    !diagnostics.portal.remoteDesktop &&
    getComputerUseConfig().wayland_virtual_input === "off"
  ) {
    hints.push(
      `Compositor '${diagnostics.compositor ?? "unknown"}' does not expose XDG RemoteDesktop/EIS. Set wayland_virtual_input to "opt_in" in computer-use config if you want wlroots virtual-input fallback.`,
    );
  }
  return hints.length > 0 ? hints.join(" ") : undefined;
}

function requiredLinuxKinds(diagnostics: PlatformDiagnostics) {
  const config = getComputerUseConfig();
  if (
    config.linux_session_mode === "virtual_compositor" ||
    diagnostics.displayServer === "x11" ||
    diagnostics.displayServer === "virtual"
  ) {
    return linuxAccessibilityOnlyKinds;
  }
  return linuxAllPermissionKinds;
}

export async function releaseLinuxOwnership(signal?: AbortSignal): Promise<boolean> {
  return linuxHelper.release(signal);
}

export async function linuxForegroundSection(
  op: "acquire" | "release",
  waitMs: number,
  signal?: AbortSignal,
  acquireId?: string,
): Promise<boolean | undefined> {
  const result = await linuxHelper.foregroundSection(op, waitMs, signal, acquireId);
  if (result === undefined) return undefined;
  return op === "acquire" ? result.acquired === true : result.released === true;
}

export async function resetLinuxPortalSession(signal?: AbortSignal): Promise<JsonObject> {
  const result = await linuxHelper.command("resetPortalSession", {}, { signal, timeoutMs: 35_000 });
  if (isJsonObject(result) && result.portalRestoreWarning)
    throw new Error("Could not clear the portal restore token. Unlock the keyring and retry.");
  return isJsonObject(result) ? result : {};
}

export async function manageLinuxGnomeExtension(
  op: "status" | "install" | "uninstall",
  signal?: AbortSignal,
): Promise<JsonObject> {
  const result = await linuxHelper.command("gnomeExtension", { op }, { signal, timeoutMs: 30_000 });
  return isJsonObject(result) ? result : {};
}

async function ensureVirtualSessionIfConfigured(signal?: AbortSignal): Promise<void> {
  const config = getComputerUseConfig();
  if (config.linux_session_mode === "live") return;
  await linuxHelper.command(
    "virtualSession",
    {
      op: "start",
      mode: config.linux_session_mode,
      compositor: config.virtual_compositor,
    },
    { signal, timeoutMs: 30_000 },
  );
}

export async function ensureLinuxReady(
  ctx: ExtensionContext,
  state: PlatformReadyState,
  signal?: AbortSignal,
): Promise<PlatformReadyState> {
  await linuxHelper.ensureInstalled(signal);
  if (!(await linuxHelper.ensureDaemon(signal))) {
    throw new Error(
      `Linux pi-computer-use helper daemon did not start. Helper: ${LINUX_HELPER_EXECUTABLE_PATH}`,
    );
  }
  let helperDiagnostics = await linuxHelper.ensureProtocol(signal);
  assertPlatformArchitecture("Linux", helperDiagnostics);
  if (state.session && linuxHelper.coordinatesSessions) linuxHelper.adoptSession(state.session);
  await linuxHelper.claim(signal);
  if (getComputerUseConfig().linux_session_mode !== "live") {
    await ensureVirtualSessionIfConfigured(signal);
    helperDiagnostics = await linuxHelper.ensureProtocol(signal);
  }

  const now = Date.now();
  const kinds = requiredLinuxKinds(helperDiagnostics);
  if (
    now - state.lastPermissionCheckAt < 2_000 &&
    state.helperDiagnostics?.pid === helperDiagnostics.pid &&
    kinds.every(
      ({ kind }) => state.permissionStatus?.[kind] === true && helperDiagnostics[kind] === true,
    )
  ) {
    return { ...state, helperDiagnostics };
  }

  let permissionStatus = await checkLinuxPermissions(signal);
  let lastPermissionCheckAt = now;
  if (kinds.some(({ kind }) => !permissionStatus[kind])) {
    permissionStatus = await ensurePermissions(
      ctx,
      {
        kinds,
        initialStatus: permissionStatus,
        canRestoreWithoutUI:
          getComputerUseConfig().linux_session_mode === "live" &&
          helperDiagnostics.displayServer === "wayland" &&
          permissionStatus.portalRestoreAvailable === true &&
          (!permissionStatus.screenRecording || !permissionStatus.remoteDesktop),
        copy: {
          nonInteractiveError: (helperPath) =>
            `pi-computer-use Linux setup requires an interactive session. ${LINUX_GRANT_INSTRUCTIONS}\nHelper path: ${helperPath}`,
          prompt: linuxPermissionPrompt,
          incompleteError: (helperPath) =>
            `pi-computer-use Linux setup is incomplete. ${LINUX_GRANT_INSTRUCTIONS} Helper path: ${helperPath}`,
          readyMessage: "pi-computer-use Linux helper is ready.",
          stillMissing: linuxMissingMessage,
        },
        checkPermissions: checkLinuxPermissions,
        registerPermissions: registerLinuxPermissions,
        openPermissionPane: async (kind, permissionSignal) => {
          if (kind === "accessibility") {
            await linuxHelper.command("openPermissionPane", { kind }, { signal: permissionSignal });
          } else {
            await registerLinuxPermissions(permissionSignal);
          }
        },
        permissionHint: permissionHintFor(permissionStatus, helperDiagnostics),
      },
      LINUX_HELPER_EXECUTABLE_PATH,
      signal,
    );
    helperDiagnostics = await linuxHelper.ensureProtocol(signal);
    lastPermissionCheckAt = Date.now();
  }

  return { permissionStatus, lastPermissionCheckAt, helperDiagnostics };
}
