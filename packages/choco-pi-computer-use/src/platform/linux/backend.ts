import os from "node:os";
import path from "node:path";
import { getComputerUseConfig } from "../../config.ts";
import type { JsonObject } from "../../json.ts";
import { executableCandidatesOnPath } from "../browser-path.ts";
import { createProtocol8Backend } from "../protocol8-backend.ts";
import { runProcess } from "../run-process.ts";
import type { ComputerUsePlatformBackend, ManagedBrowserKind } from "../types.ts";
import { linuxHelper } from "./helper.ts";
import { ensureLinuxReady, linuxForegroundSection, releaseLinuxOwnership } from "./permissions.ts";

const LINUX_RELEASE_TIMEOUT_MS = 2_500;

function normalizedProcessName(appName: string): string {
  return appName
    .toLowerCase()
    .split("/")
    .pop()!
    .replace(/\.desktop$/i, "");
}

function classifyBrowser(appName: string): false | "chromium" | "firefox" {
  switch (normalizedProcessName(appName)) {
    case "chrome":
    case "google-chrome":
    case "google-chrome-stable":
    case "chromium":
    case "chromium-browser":
    case "microsoft-edge":
    case "microsoft-edge-stable":
    case "brave":
    case "brave-browser":
    case "vivaldi":
    case "vivaldi-stable":
    case "opera":
      return "chromium";
    case "firefox":
    case "firefox-esr":
      return "firefox";
    default:
      return false;
  }
}

function linuxObserveFields(): JsonObject {
  const config = getComputerUseConfig();
  return {
    sessionMode: config.linux_session_mode,
    virtualCompositor: config.virtual_compositor,
  };
}

function linuxActFields(): JsonObject {
  const config = getComputerUseConfig();
  return {
    waylandVirtualInput: config.wayland_virtual_input,
    sessionMode: config.linux_session_mode,
    virtualCompositor: config.virtual_compositor,
  };
}

async function shutdownLinux(): Promise<void> {
  try {
    await releaseLinuxOwnership(AbortSignal.timeout(LINUX_RELEASE_TIMEOUT_MS));
  } catch {}
}

async function openLinuxBrowserLocation(
  _target: { appName: string; bundleId?: string },
  url: string,
  signal?: AbortSignal,
): Promise<boolean> {
  try {
    await runProcess("xdg-open", [url], 10_000, signal);
    return true;
  } catch {
    return false;
  }
}

const protocol8Linux = createProtocol8Backend({
  helper: linuxHelper,
  extraObserveFields: linuxObserveFields,
  extraActFields: linuxActFields,
});

export const linuxBackend: ComputerUsePlatformBackend = {
  name: "linux",
  shutdown: shutdownLinux,
  foregroundSection: linuxForegroundSection,
  ensureReady: ensureLinuxReady,
  ...protocol8Linux,
  isBrowserApp(appName: string): boolean {
    return classifyBrowser(appName) !== false;
  },
  isChromeFamilyApp(appName: string): boolean {
    return classifyBrowser(appName) === "chromium";
  },
  openBrowserLocation: openLinuxBrowserLocation,
  managedBrowserExecutableCandidates(browser: ManagedBrowserKind): string[] {
    const installCandidates =
      browser === "helium"
        ? [
            "/usr/bin/helium",
            "/usr/bin/helium-browser",
            "/opt/helium/chrome",
            path.join(os.homedir(), ".local", "helium", "chrome"),
          ]
        : [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
          ];
    const pathNames =
      browser === "helium"
        ? ["helium", "helium-browser"]
        : ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];
    return [...new Set([...installCandidates, ...executableCandidatesOnPath(pathNames)])];
  },
};
