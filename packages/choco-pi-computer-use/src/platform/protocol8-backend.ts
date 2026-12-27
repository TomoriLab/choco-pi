import type { RuntimeValue } from "@choco-pi/shared/runtime-values";
import {
  AppBlockedError,
  appBlockFor,
  DEFAULT_BLOCKED_APPS,
  effectiveAppBlocklist,
  type AppBlock,
  type EffectiveAppBlocklist,
} from "../app-policy.ts";
import { getComputerUseConfig } from "../config.ts";
import {
  isJsonObject,
  isNumber,
  jsonValueOf,
  type JsonField,
  type JsonObject,
  type JsonValue,
} from "../json.ts";
import { parseLookResponse, type LookResponse } from "../outline.ts";
import {
  arrayOrKeyedField,
  toBoolean,
  toFiniteNumber,
  toOptionalInteger,
  toOptionalString,
} from "./coerce.ts";
import {
  decodeFocusWindowResult,
  decodeFrontmostResponse,
  decodeHelperActResult,
  decodeReadTextResponse,
  decodeWaitForResponse,
} from "./helper-contracts.ts";
import type {
  ComputerUsePlatformBackend,
  FramePoints,
  HelperActResult,
  HelperAppBlock,
  PlatformActRequest,
  PlatformApp,
  PlatformFocusWindowResult,
  PlatformFrontmostResult,
  PlatformObserveRequest,
  PlatformReadTextRequest,
  PlatformReadTextResponse,
  PlatformRestoreUserFocusRequest,
  PlatformRestoreUserFocusResult,
  PlatformRoot,
  PlatformRootKind,
  PlatformRootQuery,
  PlatformTarget,
  PlatformWaitForRequest,
  PlatformWaitForResponse,
} from "./types.ts";
import { HelperCommandError } from "./uds-helper-client.ts";

class HelperAppBlockedError extends AppBlockedError {
  readonly effectPossible = false;
  readonly inputSent = false;
}

export interface Protocol8CommandClient {
  command(
    cmd: string,
    args: RuntimeValue,
    options?: { timeoutMs?: number; signal?: AbortSignal },
  ): Promise<JsonField>;
}

export interface Protocol8BackendOptions {
  readonly helper: Protocol8CommandClient;
  readonly extraObserveFields?: () => JsonObject;
  readonly extraActFields?: () => JsonObject;
}

function helperAppBlock(block: HelperAppBlock): AppBlock {
  const decided = appBlockFor({ bundleId: block.bundleId, pid: block.pid });
  if (decided) return decided;
  const matched = block.bundleId ?? `pid ${block.pid}`;
  if (block.match === "helper") return { reason: "helper", matched };
  if (block.match === "pid") return { reason: "host_app", matched: `pid ${block.pid}` };
  const wanted = block.bundleId?.toLowerCase();
  const builtIn = DEFAULT_BLOCKED_APPS.find((app) => app.bundleId.toLowerCase() === wanted);
  return builtIn
    ? { reason: builtIn.reason, matched: builtIn.bundleId }
    : { reason: "user_blocked", matched };
}

export async function mapAppBlocked<T>(run: () => Promise<T>): Promise<T> {
  try {
    return await run();
  } catch (error) {
    if (
      error instanceof HelperCommandError &&
      error.code === "app_blocked" &&
      error.appBlock &&
      error.appBlock.match !== "unknown_owner"
    ) {
      const block = error.appBlock;
      throw new HelperAppBlockedError(
        { appName: block.appName ?? `pid ${block.pid}`, bundleId: block.bundleId, pid: block.pid },
        helperAppBlock(block),
      );
    }
    throw error;
  }
}

export function withAppBlocklist<T extends object>(
  args: T,
): T & { appBlocklist: EffectiveAppBlocklist } {
  return { ...args, appBlocklist: effectiveAppBlocklist() };
}

interface ListRootsArgs {
  pid?: number;
  title?: string;
}

interface RestoreUserFocusArgs {
  pid: number;
  windowRef?: string;
  windowId?: number;
  windowTitle?: string;
  expectedFrontmostPid?: number;
  foregroundGrant: true;
}

function windowSourceOf(value: string | undefined): PlatformFrontmostResult["windowSource"] {
  return value === "focused" || value === "main" || value === "unknown" ? value : undefined;
}

function integerOf(value: number | undefined): number | undefined {
  return isNumber(value) && Number.isFinite(value) ? Math.trunc(value) : undefined;
}

function isPlatformRootKind(value: JsonField): value is PlatformRootKind {
  return (
    value === "window" ||
    value === "menu" ||
    value === "sheet" ||
    value === "popover" ||
    value === "dialog"
  );
}

function parseApps(result: JsonValue): PlatformApp[] {
  const array = arrayOrKeyedField(result, "apps");
  if (!Array.isArray(array)) return [];

  return array
    .map((value): PlatformApp | undefined => {
      const raw = isJsonObject(value) ? value : {};
      const pid = Math.trunc(toFiniteNumber(raw.pid, NaN));
      if (!Number.isFinite(pid) || pid <= 0) return undefined;
      return {
        appName: toOptionalString(raw.appName) ?? "Unknown App",
        bundleId: toOptionalString(raw.bundleId ?? raw.desktopId),
        pid,
        isFrontmost: toBoolean(raw.isFrontmost),
      };
    })
    .filter((item): item is PlatformApp => Boolean(item));
}

function parseFramePoints(raw: JsonField): FramePoints {
  const record = isJsonObject(raw) ? raw : {};
  const frame = isJsonObject(record.framePoints) ? record.framePoints : {};
  return {
    x: toFiniteNumber(frame.x, 0),
    y: toFiniteNumber(frame.y, 0),
    w: Math.max(1, toFiniteNumber(frame.w, 1)),
    h: Math.max(1, toFiniteNumber(frame.h, 1)),
  };
}

function parseRoots(result: JsonValue): PlatformRoot[] {
  const array = arrayOrKeyedField(result, "roots");
  if (!Array.isArray(array)) return [];

  return array.map((value): PlatformRoot => {
    const raw = isJsonObject(value) ? value : {};
    const root: PlatformRoot = {
      kind: isPlatformRootKind(raw.kind) ? raw.kind : "window",
      rootRef: toOptionalString(raw.rootRef ?? raw.windowRef),
      windowRef: toOptionalString(raw.windowRef ?? raw.rootRef),
      windowId: toOptionalInteger(raw.windowId),
      pid: toOptionalInteger(raw.pid),
      appName: toOptionalString(raw.appName),
      bundleId: toOptionalString(raw.bundleId ?? raw.desktopId),
      title: toOptionalString(raw.title) ?? "",
      role: toOptionalString(raw.role),
      subrole: toOptionalString(raw.subrole),
      framePoints: parseFramePoints(raw),
      scaleFactor: Math.max(1, toFiniteNumber(raw.scaleFactor, 1)),
      zOrder: Math.trunc(toFiniteNumber(raw.zOrder, 0)),
      isMinimized: toBoolean(raw.isMinimized),
      isOnscreen: toBoolean(raw.isOnscreen),
      isMain: toBoolean(raw.isMain),
      isFocused: toBoolean(raw.isFocused),
      isModal: toBoolean(raw.isModal),
      metadata: isJsonObject(raw.metadata) ? raw.metadata : {},
    };
    if (raw.offSpace === true) {
      root.offSpace = true;
      root.isOnscreen = false;
      if (
        raw.offSpaceAccess === "resolved" ||
        raw.offSpaceAccess === "unresolved" ||
        raw.offSpaceAccess === "not_checked"
      )
        root.offSpaceAccess = raw.offSpaceAccess;
    }
    return root;
  });
}

function helperAction(request: PlatformActRequest) {
  if (!("focus" in request.target)) return { ...request };
  const focusResolution: NonNullable<PlatformActRequest["focusResolution"]> = "ax_focused_element";
  return {
    ...request,
    target: request.target.focus,
    focusResolution,
    params: { ...request.params, preserveFocus: true },
  };
}

export type Protocol8BackendMethods = Pick<
  ComputerUsePlatformBackend,
  | "listApps"
  | "listRoots"
  | "getFrontmost"
  | "focusWindow"
  | "restoreUserFocus"
  | "observe"
  | "act"
  | "actBatch"
  | "readText"
  | "waitFor"
>;

function protocol8RootMethods(
  helper: Protocol8CommandClient,
): Pick<
  Protocol8BackendMethods,
  "listApps" | "listRoots" | "getFrontmost" | "focusWindow" | "restoreUserFocus"
> {
  return {
    async listApps(signal?: AbortSignal): Promise<PlatformApp[]> {
      return parseApps(jsonValueOf(await helper.command("listApps", {}, { signal })));
    },

    async listRoots(query: PlatformRootQuery, signal?: AbortSignal): Promise<PlatformRoot[]> {
      const args: ListRootsArgs = {};
      if (Number.isFinite(query.pid)) args.pid = Math.trunc(query.pid!);
      if (query.title?.trim()) args.title = query.title.trim();
      return parseRoots(
        jsonValueOf(await helper.command("listRoots", withAppBlocklist({ ...args }), { signal })),
      );
    },

    async getFrontmost(signal?: AbortSignal): Promise<PlatformFrontmostResult> {
      const result = decodeFrontmostResponse(await helper.command("getFrontmost", {}, { signal }));
      const pid = Math.trunc(toFiniteNumber(result.pid, NaN));
      if (!Number.isFinite(pid) || pid <= 0) {
        throw new Error("No frontmost app was available for screenshot targeting.");
      }
      const windowSource = windowSourceOf(result.windowSource);
      const front: PlatformFrontmostResult = {
        appName: toOptionalString(result.appName) ?? "Unknown App",
        bundleId: toOptionalString(result.bundleId),
        pid,
      };
      if (windowSource) front.windowSource = windowSource;
      if (windowSource === "unknown") return front;
      front.windowTitle = toOptionalString(result.windowTitle);
      front.windowId = integerOf(result.windowId);
      front.rootRef = toOptionalString(result.windowRef);
      return front;
    },

    async focusWindow(
      target: PlatformTarget,
      signal?: AbortSignal,
    ): Promise<PlatformFocusWindowResult> {
      return decodeFocusWindowResult(
        await mapAppBlocked(() =>
          helper.command("focusWindow", withAppBlocklist({ ...target }), { signal }),
        ),
      );
    },

    async restoreUserFocus(
      request: PlatformRestoreUserFocusRequest,
      signal?: AbortSignal,
    ): Promise<PlatformRestoreUserFocusResult> {
      const args: RestoreUserFocusArgs = {
        pid: Math.trunc(request.pid),
        foregroundGrant: true,
      };
      const windowRef = request.windowRef?.trim();
      if (windowRef) args.windowRef = windowRef;
      const windowId = integerOf(request.windowId);
      if (windowId !== undefined) args.windowId = windowId;
      const windowTitle = request.windowTitle?.trim();
      if (windowTitle) args.windowTitle = windowTitle;
      const expected = integerOf(request.expectedFrontmostPid);
      if (expected !== undefined) args.expectedFrontmostPid = expected;
      const raw = await helper.command("restoreUserFocus", args, { signal });
      if (!isJsonObject(raw))
        throw new Error("Helper restoreUserFocus returned an invalid result.");
      return {
        restored: toBoolean(raw.restored),
        appRestored: toBoolean(raw.appRestored),
        windowRestored: toBoolean(raw.windowRestored),
        appName: toOptionalString(raw.appName),
        windowTitle: toOptionalString(raw.windowTitle),
        reason: toOptionalString(raw.reason),
        windowMatch: toOptionalString(raw.windowMatch),
        frontmostPid: isNumber(raw.frontmostBefore) ? integerOf(raw.frontmostBefore) : undefined,
      };
    },
  };
}

function protocol8ObservationMethods({
  helper,
  extraObserveFields,
}: Protocol8BackendOptions): Pick<Protocol8BackendMethods, "observe" | "readText" | "waitFor"> {
  return {
    async observe(
      request: PlatformObserveRequest,
      options?: { timeoutMs?: number; signal?: AbortSignal },
    ): Promise<LookResponse> {
      const extra = extraObserveFields ? extraObserveFields() : {};
      return parseLookResponse(
        jsonValueOf(
          await mapAppBlocked(() =>
            helper.command(
              "look",
              withAppBlocklist({
                baseLookId: request.baseLookId,
                windowId: request.target.windowId,
                windowRef: request.target.rootRef,
                pid: request.target.pid,
                maxDimension: request.maxDimension,
                readText: request.readText,
                scopeRef: request.scopeRef,
                includeImage: request.includeImage,
                backgroundDelivery: request.backgroundDelivery,
                ...extra,
              }),
              options,
            ),
          ),
        ),
      );
    },

    async readText(
      args: PlatformReadTextRequest,
      options?: { timeoutMs?: number; signal?: AbortSignal },
    ): Promise<PlatformReadTextResponse> {
      const result = await mapAppBlocked(() =>
        helper.command("axReadText", withAppBlocklist({ ...args }), options),
      );
      return decodeReadTextResponse("axReadText", result);
    },

    async waitFor(
      args: PlatformWaitForRequest,
      options?: { timeoutMs?: number; signal?: AbortSignal },
    ): Promise<PlatformWaitForResponse> {
      const result = await mapAppBlocked(() =>
        helper.command("axWaitFor", withAppBlocklist({ ...args }), options),
      );
      return decodeWaitForResponse("axWaitFor", result);
    },
  };
}

function protocol8ActMethods({
  helper,
  extraActFields,
}: Protocol8BackendOptions): Pick<Protocol8BackendMethods, "act" | "actBatch"> {
  return {
    async act(
      request: PlatformActRequest,
      options?: { timeoutMs?: number; signal?: AbortSignal },
    ): Promise<HelperActResult> {
      const extra = extraActFields ? extraActFields() : {};
      const result = await mapAppBlocked(() =>
        helper.command(
          "act",
          withAppBlocklist({
            ...helperAction(request),
            cursorOverlay: getComputerUseConfig().cursor_overlay,
            ...extra,
          }),
          options,
        ),
      );
      return decodeHelperActResult("act", result);
    },

    async actBatch(
      requests: PlatformActRequest[],
      options?: { timeoutMs?: number; signal?: AbortSignal },
    ): Promise<HelperActResult> {
      const cursorOverlay = getComputerUseConfig().cursor_overlay;
      const extra = extraActFields ? extraActFields() : {};
      const result = await mapAppBlocked(() =>
        helper.command(
          "actBatch",
          withAppBlocklist({
            actions: requests.map((request) => ({
              ...helperAction(request),
              cursorOverlay,
              ...extra,
            })),
          }),
          options,
        ),
      );
      return decodeHelperActResult("actBatch", result);
    },
  };
}

export function createProtocol8Backend(options: Protocol8BackendOptions): Protocol8BackendMethods {
  return {
    ...protocol8RootMethods(options.helper),
    ...protocol8ObservationMethods(options),
    ...protocol8ActMethods(options),
  };
}
