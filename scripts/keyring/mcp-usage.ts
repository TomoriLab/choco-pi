import { lstat, readFile } from "node:fs/promises";
import { join } from "node:path";
import { jsonObjectOf, parseJsonValue, type JsonData } from "@choco-pi/shared/json";
import { errorCode, isString } from "@choco-pi/shared/value-guards";
import { parseArgs } from "@earendil-works/pi-coding-agent";

const unrelated = new Set(["auth", "config", "install", "list", "remove", "uninstall", "update"]);
const globalFlags = new Set(["--offline", "--verbose", "--approve", "-a", "--no-approve", "-na"]);

function commandIndex(args: string[]): number {
  let i = 0;
  while (i < args.length) {
    if (args[i] === "--agent-dir") i += 2;
    else if (globalFlags.has(args[i])) i++;
    else break;
  }
  return i;
}

async function projectConfigExists(cwd: string): Promise<boolean> {
  try {
    await lstat(join(cwd, ".pi", "mcp.json"));
    return true;
  } catch (error) {
    if (errorCode(error) === "ENOENT" || errorCode(error) === "ENOTDIR") return false;
    throw error;
  }
}

function usesOAuth(entry: JsonData): boolean {
  const server = jsonObjectOf(entry);
  if (!server || !isString(server.url) || server.enabled === false || server.auth) return false;
  return !Object.keys(jsonObjectOf(server.headers) ?? {}).some(
    (name) => name.toLowerCase() === "authorization",
  );
}

async function hasOAuthServer(agentDir: string): Promise<boolean> {
  const file = join(agentDir, "mcp.json");
  try {
    const info = await lstat(file);
    if (!info.isFile()) return info.isSymbolicLink();
    const raw = await readFile(file, "utf8");
    const config = jsonObjectOf(parseJsonValue(raw.replace(/^\uFEFF/u, "")));
    const servers = jsonObjectOf(config?.mcpServers);
    return Object.values(servers ?? {}).some(usesOAuth);
  } catch (error) {
    if (errorCode(error) === "ENOENT" || error instanceof SyntaxError) return false;
    throw new Error("Cannot read the global MCP configuration.");
  }
}

export async function mcpUsage(
  agentDir: string,
  args: string[],
): Promise<"skip" | "existing" | "create"> {
  const start = commandIndex(args);
  const command = args[start];
  const action = args[start + 1];
  if (unrelated.has(command)) return "skip";
  const parsed = parseArgs(args);
  if (
    parsed.noMcp ||
    parsed.listModels !== undefined ||
    parsed.export ||
    parsed.help ||
    parsed.version
  )
    return "skip";
  if (command === "mcp") {
    if (action === "login") return "create";
    if (action === "logout") return "existing";
    if (action !== "list") return "skip";
  }
  const cwd = process.cwd();
  const project = parsed.projectTrustOverride !== false && (await projectConfigExists(cwd));
  return project || (await hasOAuthServer(agentDir)) ? "create" : "existing";
}
