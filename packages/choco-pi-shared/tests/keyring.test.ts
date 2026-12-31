import assert from "node:assert/strict";
import childProcess, { type ExecFileOptions } from "node:child_process";
import { randomUUID } from "node:crypto";
import { PassThrough } from "node:stream";
import test, { type TestContext } from "node:test";
import { systemKeyring } from "../src/keyring.ts";

const SCOPE = "/private/profile/agent";
const SECRET = '{"token":"synthetic-테스트"}\n';

interface Request {
  file: string;
  args: string[];
  options: ExecFileOptions;
  input: string;
}

function interceptRequests(t: TestContext, lookup: string | Error): Request[] {
  const requests: Request[] = [];
  const bus = process.env.DBUS_SESSION_BUS_ADDRESS;
  process.env.DBUS_SESSION_BUS_ADDRESS = "unix:path=/dev/null";
  t.after(() => {
    if (bus === undefined) delete process.env.DBUS_SESSION_BUS_ADDRESS;
    else process.env.DBUS_SESSION_BUS_ADDRESS = bus;
  });
  t.mock.method(
    childProcess,
    "execFile",
    (
      file: string,
      args: string[],
      options: ExecFileOptions,
      done: (error: Error | null, stdout: string, stderr: string) => void,
    ) => {
      const stdin = new PassThrough();
      const chunks: Buffer[] = [];
      stdin.on("data", (chunk: Buffer) => chunks.push(chunk));
      stdin.on("end", () => {
        requests.push({ file, args, options, input: Buffer.concat(chunks).toString("utf8") });
        if (lookup instanceof Error) done(lookup, SECRET, SECRET);
        else done(null, args[0] === "lookup" ? lookup : "", "");
      });
      return { stdin };
    },
  );
  return requests;
}

test("keyring secrets travel only on stdin and item identities are scoped to one profile", async (t) => {
  const requests = interceptRequests(t, SECRET);
  const id = randomUUID();
  const store = systemKeyring(SCOPE);
  await store.write(id, SECRET);
  await store.remove(id);
  await systemKeyring(`${SCOPE}-other`).read(id);
  assert.deepEqual(
    requests.map((r) => r.args[0]),
    ["store", "lookup", "clear", "lookup"],
  );
  assert.deepEqual(
    requests.map((r) => r.input),
    [SECRET, "", "", ""],
  );
  for (const { file, args, options } of requests) {
    assert.equal(file, "/usr/bin/secret-tool");
    assert.equal(options.shell, false);
    assert.ok(options.timeout && options.timeout > 0);
    assert.deepEqual(Object.keys(options.env ?? {}).sort(), [
      "DBUS_SESSION_BUS_ADDRESS",
      "LC_ALL",
      "XDG_RUNTIME_DIR",
    ]);
    assert.ok(args.includes(id));
    assert.ok(!args.join(" ").includes(SCOPE));
    assert.ok(!args.join(" ").includes("synthetic"));
  }
  const [write, lookup, clear, other] = requests;
  assert.deepEqual(write.args.slice(2), lookup.args.slice(1));
  assert.deepEqual(clear.args.slice(1), lookup.args.slice(1));
  assert.notDeepEqual(lookup.args, other.args);
});

test("a successful store with a different readback fails verification", async (t) => {
  interceptRequests(t, "different");
  await assert.rejects(systemKeyring(SCOPE).write(randomUUID(), SECRET), /verification failed/);
});

test("failed keyring requests discard helper errors and output", async (t) => {
  interceptRequests(t, new Error(SECRET));
  await assert.rejects(systemKeyring(SCOPE).read(randomUUID()), (error: Error) => {
    assert.match(error.message, /System keyring request failed/);
    assert.ok(!error.message.includes("synthetic"));
    assert.equal(error.cause, undefined);
    return true;
  });
});

test("keyring rejects invalid identifiers and empty secrets", async (t) => {
  const requests = interceptRequests(t, "");
  const store = systemKeyring(SCOPE);
  await assert.rejects(store.remove("--all"), /item ID/);
  await assert.rejects(store.write(randomUUID(), ""), /value/);
  assert.equal(requests.length, 0);
  await assert.rejects(store.read(randomUUID()), /empty item/);
});

test("a failed lookup counts as missing only when neither locked nor unlocked items match", async (t) => {
  const previous = process.env.DBUS_SESSION_BUS_ADDRESS;
  process.env.DBUS_SESSION_BUS_ADDRESS = "unix:path=/dev/null";
  t.after(() => {
    if (previous === undefined) delete process.env.DBUS_SESSION_BUS_ADDRESS;
    else process.env.DBUS_SESSION_BUS_ADDRESS = previous;
  });
  const { MissingKeyringItem } = await import("../src/keyring.ts");
  const store = systemKeyring(SCOPE);
  const id = randomUUID();
  let response = '{"type":"aoao","data":[[],["/locked"]]}';
  t.mock.method(
    childProcess,
    "execFile",
    (
      file: string,
      args: string[],
      _options: ExecFileOptions,
      done: (error: Error | null, stdout: string) => void,
    ) => {
      const stdin = new PassThrough();
      stdin.on("finish", () => {
        if (file === "/usr/bin/busctl") {
          assert.ok(args.includes("SearchItems"));
          assert.equal(args.at(-1), id);
          done(null, response);
        } else done(new Error("denied"), "");
      });
      return { stdin };
    },
  );
  await assert.rejects(store.read(id), /System keyring request failed/);
  await assert.rejects(store.remove(id), /System keyring request failed/);
  response = '{"type":"aoao","data":[["/item"],[]]}';
  await assert.rejects(store.read(id), /System keyring request failed/);
  response = "{}";
  await assert.rejects(store.read(id), /System keyring request failed/);
  response = '{"type":"aoao","data":[[],[]]}';
  await assert.rejects(store.read(id), MissingKeyringItem);
  await store.remove(id);
});
