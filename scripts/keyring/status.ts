import { execFile } from "node:child_process";
import { constants } from "node:fs";
import { access, readlink } from "node:fs/promises";
import { basename } from "node:path";
import { promisify } from "node:util";
import { arr, compile, lit, num, obj } from "@earendil-works/pi-schema";
import { parseJsonValue } from "@choco-pi/shared/json";

const run = promisify(execFile);
const isOwner = compile(obj({ type: lit("u"), data: arr(num({ minimum: 1 })) })).check;
const service = "org.freedesktop.secrets";

export function providerName(executable: string): string {
  switch (basename(executable)) {
    case "gnome-keyring-daemon":
      return "GNOME Keyring";
    case "kwalletd5":
    case "kwalletd6":
    case "ksecretd":
      return "KDE KWallet";
    default:
      return "Secret Service (other provider)";
  }
}

async function activeProvider(): Promise<string> {
  const { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR } = process.env;
  try {
    const result = await run(
      "/usr/bin/busctl",
      [
        "--user",
        "--auto-start=no",
        "--json=short",
        "--timeout=3s",
        "call",
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetConnectionUnixProcessID",
        "s",
        service,
      ],
      {
        timeout: 4000,
        maxBuffer: 16384,
        env: { DBUS_SESSION_BUS_ADDRESS, XDG_RUNTIME_DIR, LC_ALL: "C.UTF-8" },
      },
    );
    const reply = parseJsonValue(result.stdout);
    if (isOwner(reply) && reply.data.length === 1 && Number.isInteger(reply.data[0])) {
      const path = await readlink("/proc/" + String(reply.data[0]) + "/exe").catch(() => "");
      return providerName(path);
    }
  } catch {
    return "No active Secret Service detected";
  }
  return "Unknown Secret Service provider";
}

export async function keyringStatus(): Promise<string> {
  const provider = await activeProvider();
  const installed = await access("/usr/bin/secret-tool", constants.X_OK).then(
    () => true,
    () => false,
  );
  return [
    "Provider: " + provider,
    "D-Bus: " + service,
    "secret-tool: " + (installed ? "installed" : "missing"),
    "This check does not unlock the keyring or read credentials.",
  ].join("\n");
}
