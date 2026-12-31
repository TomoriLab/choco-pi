import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test, { type TestContext } from "node:test";
import { promisify } from "node:util";

const run = promisify(execFile);
const launcher = resolve("bin/choco-pi");

async function profile(t: TestContext) {
  const dir = await mkdtemp(join(tmpdir(), "pi-login-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const home = join(dir, "home");
  const agent = join(home, "agent");
  const env = {
    HOME: dir,
    CHOCO_PI_HOME: home,
    PI_OFFLINE: "1",
    DBUS_SESSION_BUS_ADDRESS: "unix:path=" + join(dir, "unavailable"),
    PATH: process.env.PATH,
  };
  const command = (args: string[]) => run(launcher, args, { cwd: dir, env, timeout: 15000 });
  await command(["self", "setup"]);
  return { agent, env, command };
}

test(
  "the Linux launcher keeps provider-only commands usable without an MCP keyring",
  { skip: process.platform !== "linux" },
  async (t) => {
    const { agent, command } = await profile(t);
    const auth = join(agent, "auth.json");
    const encrypted = join(agent, "mcp-auth.json");
    const status = await command(["auth", "keyring-status"]);
    assert.match(status.stdout, /No active Secret Service detected/);
    assert.doesNotMatch(status.stdout, /GNOME Keyring|KDE KWallet/);
    await assert.rejects(readFile(auth), { code: "ENOENT" });
    await writeFile(join(agent, "mcp.json"), '{"mcpServers":{}}');
    await command(["--no-mcp", "--no-extensions", "--list-models"]);
    await assert.rejects(readFile(encrypted), { code: "ENOENT" });
    await assert.rejects(readFile(auth), { code: "ENOENT" });
    await writeFile(encrypted, '{"test":{"tokens":{"access_token":"fixture"}}}');
    await command(["--no-mcp", "--no-extensions", "--list-models"]);
    await writeFile(
      auth,
      JSON.stringify({
        anthropic: { type: "api_key", keyring: "11111111-1111-4111-8111-111111111111" },
      }),
    );
    const listed = await command(["--no-mcp", "--no-extensions", "--list-models"]);
    assert.match(listed.stderr, /keyring/i);
    assert.doesNotMatch(listed.stdout, /11111111/);
    await rm(auth);
    await assert.rejects(command(["mcp", "login", "test"]), /keyring/);
    assert.equal(
      await readFile(encrypted, "utf8"),
      '{"test":{"tokens":{"access_token":"fixture"}}}',
    );
  },
);

test(
  "a real Linux Pi login must not persist credentials if the keyring is unavailable",
  { skip: process.platform !== "linux" },
  async (t) => {
    try {
      await access("/usr/bin/script");
    } catch {
      t.skip("requires util-linux script");
      return;
    }
    const { agent, env } = await profile(t);
    const attempt = run(
      "/usr/bin/script",
      ["-qec", "bin/choco-pi auth login anthropic --api-key", "/dev/null"],
      { env, timeout: 15000 },
    );
    attempt.child.stdout?.setEncoding("utf8");
    let prompted = false;
    attempt.child.stdout?.on("data", (chunk: string) => {
      if (!prompted && chunk.includes("API key")) {
        prompted = true;
        attempt.child.stdin?.end("synthetic-unsafe-fallback\r");
      }
    });
    await assert.rejects(
      attempt,
      (error) =>
        error instanceof Error && "stdout" in error && String(error.stdout).includes("keyring"),
    );
    assert.equal(prompted, true);
    await assert.rejects(readFile(join(agent, "auth.json")), { code: "ENOENT" });
  },
);

test(
  "an incomplete Linux installation cannot run the stock credential writer",
  { skip: process.platform !== "linux" },
  async (t) => {
    const { agent, env } = await profile(t);
    const root = join(agent, "incomplete");
    const bin = join(root, "bin");
    const bundle = join(root, "node_modules/@earendil-works/pi-coding-agent/dist/bundle");
    await mkdir(bin, { recursive: true });
    await mkdir(bundle, { recursive: true });
    const copy = join(bin, "choco-pi");
    await writeFile(copy, await readFile(launcher), { mode: 0o700 });
    await writeFile(join(bundle, "cli.js"), "");
    await assert.rejects(
      run(copy, ["auth", "login", "anthropic", "--api-key"], { env }),
      /keyring\/launch\.ts/,
    );
  },
);
