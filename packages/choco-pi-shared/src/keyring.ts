import childProcess from "node:child_process";
import { createHash } from "node:crypto";
import { isAbsolute } from "node:path";
import { arr, compile, lit, obj, str } from "@earendil-works/pi-schema";
import { parseJsonValue } from "./json.ts";

export interface SecretStore {
  read(id: string): Promise<string>;
  write(id: string, value: string): Promise<void>;
  remove(id: string): Promise<void>;
}

const ITEM_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u;
const MAX_BYTES = 1024 * 1024;
export class MissingKeyringItem extends Error {}
export class KeyringUnavailable extends Error {}

const searchResult = compile(obj({ type: lit("aoao"), data: arr(arr(str())) })).check;

async function confirmedAbsent(attributes: string[]): Promise<boolean> {
  const { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR } = process.env;
  const args = [
    "--user",
    "--json=short",
    "--timeout=3s",
    "call",
    "org.freedesktop.secrets",
    "/org/freedesktop/secrets",
    "org.freedesktop.Secret.Service",
    "SearchItems",
    "a{ss}",
    String(attributes.length / 2),
    ...attributes,
  ];
  try {
    const raw = await new Promise<string>((resolve, reject) => {
      const child = childProcess.execFile(
        "/usr/bin/busctl",
        args,
        {
          env: { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR, LC_ALL: "C.UTF-8" },
          timeout: 4000,
          maxBuffer: 16384,
          encoding: "utf8",
        },
        (error, output) => {
          if (error) reject(new Error("Keyring metadata unavailable."));
          else resolve(output);
        },
      );
      child.stdin?.end();
    });
    const result = parseJsonValue(raw);
    return (
      searchResult(result) &&
      result.data.length === 2 &&
      result.data.every((items) => items.length === 0)
    );
  } catch {
    return false;
  }
}

function runSecretTool(args: string[], input?: string): Promise<string> {
  const { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR } = process.env;
  return new Promise<string>((resolve, reject) => {
    const child = childProcess.execFile(
      "/usr/bin/secret-tool",
      args,
      {
        env: { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR, LC_ALL: "C.UTF-8" },
        shell: false,
        timeout: 15_000,
        killSignal: "SIGKILL",
        maxBuffer: MAX_BYTES,
        encoding: "utf8",
      },
      (error, stdout) => {
        if (error) reject(new Error("secret-tool failed."));
        else resolve(stdout);
      },
    );
    child.stdin?.once("error", reject);
    child.stdin?.end(input);
  }).catch(() => {
    throw new KeyringUnavailable(
      "System keyring request failed. Check secret-tool and unlock GNOME Keyring or KDE KWallet.",
    );
  });
}

export function systemKeyring(scope: string): SecretStore {
  if (!isAbsolute(scope)) throw new Error("Invalid system keyring scope.");
  const profile = createHash("sha256").update(scope).digest("hex");
  function attributes(id: string): string[] {
    if (!ITEM_ID.test(id)) throw new Error("Invalid system keyring item ID.");
    return ["application", "choco-pi", "profile", profile, "id", id];
  }

  async function read(id: string): Promise<string> {
    const fields = attributes(id);
    let value;
    try {
      value = await runSecretTool(["lookup", ...fields]);
    } catch (error) {
      if (await confirmedAbsent(fields))
        throw new MissingKeyringItem("System keyring item is missing.");
      throw error;
    }
    if (!value) throw new Error("System keyring returned an empty item.");
    return value;
  }

  return {
    read,
    async write(id, value) {
      if (!value || value.includes("\0") || Buffer.byteLength(value) > MAX_BYTES) {
        throw new Error("Invalid system keyring value.");
      }
      await runSecretTool(["store", "--label=choco-pi", ...attributes(id)], value);
      if ((await read(id)) !== value) throw new Error("System keyring verification failed.");
    },
    async remove(id) {
      const fields = attributes(id);
      try {
        await runSecretTool(["clear", ...fields]);
      } catch (error) {
        if (!(await confirmedAbsent(fields))) throw error;
      }
    },
  };
}
