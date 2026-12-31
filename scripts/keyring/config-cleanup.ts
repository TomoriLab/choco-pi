import { mkdir, readdir, readlink, unlink, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { jsonObjectOf, parseJsonValue } from "@choco-pi/shared/json";
import { withKeyringLock } from "@choco-pi/shared/keyring-cleanup";
import { systemKeyring } from "@choco-pi/shared/keyring";
import { errorCode } from "@choco-pi/shared/value-guards";
import {
  checkDirectory,
  configRoot,
  snapshot,
  type ConfigOptions,
  type ConfigRoot,
  type FileName,
} from "./config-files.ts";

const receipt =
  /^([0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})\.(models\.json|mcp\.json)\.([a-f0-9]{64})$/u;

export function configScope(file: string, field: string): string {
  return file + "\0choco-pi:config\0" + field;
}

export async function prepareLedger(dir: string): Promise<void> {
  try {
    await mkdir(dir, { mode: 0o700 });
  } catch (error) {
    if (errorCode(error) !== "EEXIST") throw error;
  }
  await checkDirectory(dir, true);
}

export async function recordMigration(
  dir: string,
  name: FileName,
  id: string,
  field: string,
): Promise<string> {
  await checkDirectory(dir, true);
  const marker = join(dir, id + "." + name + "." + field);
  await writeFile(marker, "", { flag: "wx", mode: 0o600 });
  return marker;
}

async function ledgerEntries(root: ConfigRoot): Promise<string[]> {
  try {
    await checkDirectory(root.ledger, true);
    return await readdir(root.ledger);
  } catch (error) {
    if (errorCode(error) === "ENOENT") return [];
    throw error;
  }
}

type Candidate = { scope: string; receiptPath: string; revision: string };

async function configurationSource(root: ConfigRoot, name: string) {
  const file = join(root.root, name);
  if (!root.project && name === "models.json") {
    let target;
    try {
      target = await readlink(file);
    } catch (error) {
      if (errorCode(error) !== "EINVAL" && errorCode(error) !== "ENOENT") throw error;
    }
    const shipped = resolve(import.meta.dirname, "../../profile/models.json");
    if (target && resolve(root.root, target) === shipped) {
      const source = await snapshot(shipped);
      if (!source) throw new Error("Missing bundled models.");
      return source;
    }
  }
  return snapshot(file);
}

function referenceText(name: string, text: string): string {
  const document = jsonObjectOf(parseJsonValue(text.replace(/^\uFEFF/u, "")));
  if (!document) throw new Error("Cannot verify references.");
  const group = document[name === "models.json" ? "providers" : "mcpServers"];
  if (group !== undefined) {
    const entries = jsonObjectOf(group);
    if (!entries || Object.values(entries).some((item) => !jsonObjectOf(item)))
      throw new Error("Invalid configuration entries.");
  }
  return text + "\n" + JSON.stringify(document);
}

async function candidates(root: ConfigRoot): Promise<Map<string, Candidate>> {
  const files = new Map<string, string>();
  const stamps: string[] = [];
  const unused = new Map<string, Candidate>();
  const entries = await ledgerEntries(root);
  if (!entries.length) return unused;
  for (const name of ["models.json", "mcp.json"]) {
    const source = await configurationSource(root, name);
    if (!source) continue;
    files.set(
      source.file === join(root.root, name) ? name : "bundled",
      referenceText(name, source.content),
    );
    stamps.push([source.file, source.inode, source.changed].join(":"));
  }
  const seen = new Set<string>();
  for (const entry of entries) {
    const match = receipt.exec(entry);
    if (!match) continue;
    const [, id, name, field] = match;
    if (seen.has(id)) throw new Error("Ambiguous migration records.");
    seen.add(id);
    if (!files.has(name) || Array.from(files.values()).some((content) => content.includes(id)))
      continue;
    const receiptPath = join(root.ledger, entry);
    const marker = await snapshot(receiptPath);
    if (marker?.content !== "") throw new Error("Unexpected migration record.");
    unused.set(id, {
      scope: configScope(join(root.root, name), field),
      receiptPath,
      revision: [...stamps, marker.inode, marker.changed].join(":"),
    });
  }
  return unused;
}

export async function listUnusedConfiguredSecrets(
  agentDir: string,
  options: ConfigOptions = {},
): Promise<string[]> {
  const root = await configRoot(agentDir, options);
  if (!root) return [];
  try {
    return await withKeyringLock(root.ledger, async () =>
      Array.from((await candidates(root)).keys()).sort((a, b) => a.localeCompare(b)),
    );
  } catch {
    throw new Error(
      "Cannot verify unused keyring entries. Check both configuration files and migration records.",
    );
  }
}

export async function removeUnusedConfiguredSecret(
  agentDir: string,
  id: string,
  options: ConfigOptions = {},
  create: typeof systemKeyring = systemKeyring,
): Promise<void> {
  const root = await configRoot(agentDir, options);
  if (!root) throw new Error("No keyring migration records found.");
  try {
    await withKeyringLock(root.ledger, async (held) => {
      const candidate = (await candidates(root)).get(id);
      if (!candidate) throw new Error("Candidate not found.");
      const store = create(candidate.scope);
      if (!(await store.read(id))) throw new Error("Missing item.");
      const checked = (await candidates(root)).get(id);
      if (
        checked?.scope !== candidate.scope ||
        checked.receiptPath !== candidate.receiptPath ||
        checked.revision !== candidate.revision
      )
        throw new Error("Configuration changed.");
      held();
      await store.remove(id);
      held();
      await unlink(candidate.receiptPath);
    });
  } catch {
    throw new Error(
      "Could not confirm removal. Select a recorded, unused UUID and check the configuration and keyring.",
    );
  }
}
