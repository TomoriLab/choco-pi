import type { ExtensionContext } from "@earendil-works/pi-coding-agent";

export type PermissionAttribution = "helper-app" | "caller";
export type PermissionKind = "accessibility" | "screenRecording" | "remoteDesktop";

export interface PermissionSource {
  attribution: PermissionAttribution;
  attributionMethod?: string;
  appId?: string;
  pid?: number;
  parentPid?: number;
  executablePath?: string;
  parentPath?: string;
  parentBundleId?: string;
  os?: string;
}

export interface PermissionStatus {
  accessibility: boolean;
  screenRecording: boolean;
  remoteDesktop?: boolean;
  portalRestoreAvailable?: boolean;
  screenRecordingPreflight?: boolean;
  gnomeExtension?: "enabled" | "disabled" | "not_installed" | "not_applicable";
  source?: PermissionSource;
}

interface PermissionKindCopy {
  kind: PermissionKind;
  openOption: string;
}

interface PermissionFlowCopy {
  nonInteractiveError(helperPath: string): string;
  prompt(status: PermissionStatus, helperPath: string, hint?: string): string;
  incompleteError(helperPath: string): string;
  readyMessage: string;
  stillMissing(kinds: PermissionKind[]): string;
}

export interface PermissionBridge {
  kinds: PermissionKindCopy[];
  copy: PermissionFlowCopy;
  initialStatus?: PermissionStatus;
  canRestoreWithoutUI?: boolean;
  checkPermissions(signal?: AbortSignal): Promise<PermissionStatus>;
  registerPermissions(signal?: AbortSignal): Promise<void>;
  openPermissionPane(kind: PermissionKind, signal?: AbortSignal): Promise<void>;
  restartHelper?(signal?: AbortSignal): Promise<void>;
  permissionHint?: string;
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) throw new Error("Operation aborted.");
}

function granted(status: PermissionStatus, kind: PermissionKind): boolean {
  return status[kind] === true;
}

function allGranted(status: PermissionStatus, kinds: PermissionKindCopy[]): boolean {
  return kinds.every(({ kind }) => granted(status, kind));
}

function missingKinds(status: PermissionStatus, kinds: PermissionKindCopy[]): PermissionKind[] {
  return kinds.flatMap(({ kind }) => (granted(status, kind) ? [] : [kind]));
}

async function preparePermissions(
  bridge: PermissionBridge,
  hasUI: boolean,
  signal?: AbortSignal,
): Promise<PermissionStatus> {
  const status = bridge.initialStatus ?? (await bridge.checkPermissions(signal));
  throwIfAborted(signal);
  if (allGranted(status, bridge.kinds) || (!hasUI && !bridge.canRestoreWithoutUI)) return status;
  if (bridge.restartHelper) {
    await bridge.registerPermissions(signal).catch(() => undefined);
    return status;
  }
  await bridge.registerPermissions(signal);
  throwIfAborted(signal);
  return bridge.checkPermissions(signal);
}

export async function ensurePermissions(
  ctx: ExtensionContext,
  bridge: PermissionBridge,
  helperPath: string,
  signal?: AbortSignal,
): Promise<PermissionStatus> {
  const hasUI = ctx.hasUI;
  let status = await preparePermissions(bridge, hasUI, signal);
  throwIfAborted(signal);
  const recheck = bridge.restartHelper ? "Recheck (restarts helper)" : "Recheck";
  while (!allGranted(status, bridge.kinds)) {
    if (!hasUI) throw new Error(bridge.copy.nonInteractiveError(helperPath));

    const missing = missingKinds(status, bridge.kinds);
    const options = new Set(
      bridge.kinds.filter(({ kind }) => missing.includes(kind)).map(({ openOption }) => openOption),
    );

    const choice = await ctx.ui.select(
      bridge.copy.prompt(status, helperPath, bridge.permissionHint),
      [...options, recheck, "Cancel"],
      { signal, blockedKind: "permission" },
    );
    throwIfAborted(signal);
    if (!choice || choice === "Cancel") throw new Error(bridge.copy.incompleteError(helperPath));

    const selected = bridge.kinds.find(
      ({ kind, openOption }) => missing.includes(kind) && choice === openOption,
    );
    if (selected) {
      await bridge.openPermissionPane(selected.kind, signal);
      throwIfAborted(signal);
      if (bridge.restartHelper) continue;
    } else if (choice === recheck && bridge.restartHelper) {
      await bridge.restartHelper(signal);
      throwIfAborted(signal);
    }
    status = await bridge.checkPermissions(signal);
    throwIfAborted(signal);
    if (allGranted(status, bridge.kinds)) {
      ctx.ui.notify(bridge.copy.readyMessage, "info");
    } else if (choice === recheck) {
      ctx.ui.notify(bridge.copy.stillMissing(missingKinds(status, bridge.kinds)), "warning");
    }
  }

  return status;
}
