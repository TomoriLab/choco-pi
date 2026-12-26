import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { after } from "node:test";
import {
  CUSTOM_RUST_BINARIES_DIR_ENV,
  getBundledToolBinaryPath,
} from "@choco-pi/code-mode/tools/native/binary";
import { createViewImageTool } from "@choco-pi/code-mode/tools/view-image/tool";
import { isString } from "@choco-pi/shared/value-guards";
import { CODEX_TOOLS_ROOT_DIR } from "../packages/choco-pi-codex/src/tools/codex-binary.ts";
import { executeOpenAICodexWebRun } from "../packages/choco-pi-codex/src/tools/web-run/backend.ts";
import { makeExtensionToolContext, testModel } from "./helpers/host-fixtures.ts";
import { parseJsonRecord } from "./helpers/runtime-load.ts";

const target = `${process.platform}-${process.arch}`;
const skip = !["linux-x64", "linux-arm64", "darwin-arm64"].includes(target);
const originalEnv = process.env;
process.env = { ...originalEnv, NO_PROXY: "127.0.0.1", no_proxy: "127.0.0.1" };
delete process.env[CUSTOM_RUST_BINARIES_DIR_ENV];
delete process.env.PI_CODEX_AGENT_IDENTITY_JWT;
after(() => {
  process.env = originalEnv;
});

test(
  "bundled view_image returns the original PNG from the tool's working directory",
  { skip },
  async (t) => {
    const cwd = await mkdtemp(join(tmpdir(), "view-image-"));
    t.after(() => rm(cwd, { recursive: true, force: true }));
    const data =
      "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAH0lEQVR4AQXBAQEAAACAEP9PFyIqolARFYmoiEJFVDQsUB/hTURbbQAAAABJRU5ErkJggg==";
    await writeFile(join(cwd, "image sample.png"), Buffer.from(data, "base64"));
    const context = makeExtensionToolContext({
      cwd,
      model: { ...testModel("test", "vision"), input: ["text", "image"] },
    });
    const result = await createViewImageTool().execute(
      "image",
      { path: "image sample.png" },
      t.signal,
      undefined,
      context,
    );
    assert.deepEqual(result.content, [
      { type: "image", mimeType: "image/png", data, detail: "original" },
    ]);
  },
);

test(
  "bundled web_run sends the query and session ID to the configured search endpoint",
  { skip },
  async (t) => {
    let body = "";
    const server = createServer((request, response) => {
      request.setEncoding("utf8");
      request.on("data", (chunk: string) => {
        body += chunk;
      });
      request.on("end", () => {
        response.writeHead(request.url === "/alpha/search" ? 200 : 404, {
          "Content-Type": "application/json",
        });
        response.end(JSON.stringify({ output: "local result" }));
      });
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    t.after(() => {
      server.close();
    });
    const address = server.address();
    assert.ok(address && !isString(address));
    const baseUrl = `http://127.0.0.1:${address.port}`;
    const params = { search_query: [{ q: "local query" }] };
    const result = await executeOpenAICodexWebRun({
      binaryPath: getBundledToolBinaryPath("web_run", {}, undefined, CODEX_TOOLS_ROOT_DIR),
      params,
      provider: {
        route: "openai-codex",
        baseUrl,
        responsesUrl: `${baseUrl}/responses`,
        searchUrl: `${baseUrl}/alpha/search`,
        model: "test-model",
        token: "test-token",
        accountId: "test-account",
      },
      sessionId: "local-session",
      signal: AbortSignal.timeout(10_000),
    });
    assert.partialDeepStrictEqual(parseJsonRecord(body), { id: "local-session", commands: params });
    assert.equal(result.text, "local result");
  },
);
