import { parseArgs } from "@earendil-works/pi-coding-agent";
import { keyringStatus } from "./status.ts";
import { applyAgentDirArg, getAgentDir, checkPiStorage, startPi } from "./pi-compat.ts";
import { installMcpKeyring } from "./mcp.ts";
import { installProviderKeyring } from "./providers.ts";
import {
  migrateConfiguredSecrets,
  listUnusedConfiguredSecrets,
  removeUnusedConfiguredSecret,
} from "./config.ts";

const usage = "choco-pi auth migrate-keyring [--project] [--list-unused | --remove-unused <uuid>]";

async function configure(agentDir: string, args: string[]): Promise<void> {
  const project = args.includes("--project");
  const rest = args.filter((arg) => arg !== "--project");
  if (rest.length === 0) {
    const count = await migrateConfiguredSecrets(agentDir, undefined, { project });
    console.log(
      `Moved ${count} credential(s) from models.json and mcp.json to the system keyring.`,
    );
  } else if (rest.length === 1 && rest[0] === "--list-unused") {
    for (const id of await listUnusedConfiguredSecrets(agentDir, { project })) console.log(id);
  } else if (rest.length === 2 && rest[0] === "--remove-unused") {
    await removeUnusedConfiguredSecret(agentDir, rest[1], { project });
    console.log("Removed the unused keyring entry.");
  } else throw new Error(usage);
}

async function launch(): Promise<void> {
  const parsed = applyAgentDirArg(process.argv.slice(2));
  if (parsed.kind === "error") throw new Error(parsed.message);
  process.argv.splice(2, process.argv.length - 2, ...parsed.args);
  checkPiStorage();
  const agentDir = getAgentDir();
  process.env.CHOCO_PI_KEYRING = "1";
  const [command, action] = parsed.args;
  if (command === "auth" && action === "keyring-status") {
    if (parsed.args.length !== 2) throw new Error("Usage: choco-pi auth keyring-status");
    console.log(await keyringStatus());
    return;
  }
  if (command === "auth" && action === "migrate-keyring") {
    await configure(agentDir, parsed.args.slice(2));
    return;
  }
  if (command === "auth" && (!action || action === "help" || parsed.args.includes("--help"))) {
    console.log(
      "The Linux launcher overrides Pi's default credential storage with the system keyring.\n  choco-pi auth keyring-status\n  " +
        usage,
    );
  } else {
    await installProviderKeyring(
      agentDir,
      undefined,
      parseArgs(parsed.args).listModels !== undefined,
    );
    await installMcpKeyring(agentDir);
  }
  await startPi();
}

try {
  await launch();
} catch (error) {
  console.error("choco-pi:", error instanceof Error ? error.message : "Keyring setup failed.");
  process.exitCode = 1;
}
