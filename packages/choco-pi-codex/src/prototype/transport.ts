import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { getAgentDir, readStoredCredential } from "@earendil-works/pi-coding-agent";
import { compile, lit, num, obj, str } from "@earendil-works/pi-schema";
import { KeyringAuth, keyringEnabled } from "@choco-pi/shared/keyring-auth";
import { WebSocket } from "undici";
import {
  buildWebSocketHeaders,
  extractAccountId,
  resolveCodexWebSocketUrl,
} from "../providers/openai-codex/headers.ts";
import type { PrototypeTransport } from "./protocol.ts";
import { isWireEvent, isTextFrame, type WireEvent } from "./wire.ts";

const isOAuth = compile(
  obj({ type: lit("oauth"), expires: num(), access: str() }, { open: true }),
).check;

async function openPrototypeSocket(signal: AbortSignal): Promise<WebSocket> {
  const credential = keyringEnabled()
    ? await new KeyringAuth(join(getAgentDir(), "auth.json")).read("openai-codex")
    : readStoredCredential("openai-codex");
  signal.throwIfAborted();
  if (!isOAuth(credential) || credential.expires <= Date.now() + 120000) {
    throw new Error("prototype_requires_existing_unexpired_codex_login");
  }
  const headers = buildWebSocketHeaders(
    undefined,
    undefined,
    extractAccountId(credential.access),
    credential.access,
    randomUUID(),
  );
  return new WebSocket(resolveCodexWebSocketUrl(undefined), {
    headers: Object.fromEntries(headers),
  });
}

function waitForSocketOpen(socket: WebSocket, signal: AbortSignal): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    const opened = () => {
      cleanup();
      resolve();
    };
    const failed = () => {
      cleanup();
      reject(new Error("prototype_websocket_connect_failure"));
    };
    const cleanup = () => {
      socket.removeEventListener("open", opened);
      socket.removeEventListener("error", failed);
      socket.removeEventListener("close", failed);
      signal.removeEventListener("abort", failed);
    };
    socket.addEventListener("open", opened, { once: true });
    socket.addEventListener("error", failed, { once: true });
    socket.addEventListener("close", failed, { once: true });
    signal.addEventListener("abort", failed, { once: true });
  });
}

async function* readerEvents(
  reader: ReadableStreamDefaultReader<WireEvent>,
): AsyncGenerator<WireEvent> {
  try {
    for (;;) {
      const next = await reader.read();
      if (next.done) return;
      yield next.value;
    }
  } finally {
    reader.releaseLock();
  }
}

export async function connectPrototype(signal: AbortSignal): Promise<PrototypeTransport> {
  signal.throwIfAborted();
  const socket = await openPrototypeSocket(signal);
  if (signal.aborted) {
    socket.close();
    signal.throwIfAborted();
  }
  let ended = false;
  let controller: ReadableStreamDefaultController<WireEvent>;
  const events = new ReadableStream<WireEvent>({
    start(value) {
      controller = value;
    },
  });
  const close = () => {
    if (ended) return;
    ended = true;
    signal.removeEventListener("abort", close);
    socket.close();
    controller.close();
  };
  const fail = () => {
    if (ended) return;
    ended = true;
    signal.removeEventListener("abort", close);
    controller.error(new Error("prototype_websocket_failure"));
    socket.close();
  };
  socket.addEventListener("message", (event) => {
    if (ended) return;
    try {
      if (!isTextFrame(event.data)) {
        fail();
        return;
      }
      const parsed: unknown = JSON.parse(event.data);
      if (!isWireEvent(parsed)) {
        fail();
        return;
      }
      controller.enqueue(parsed);
    } catch {
      fail();
    }
  });
  socket.addEventListener("close", close);
  signal.addEventListener("abort", close, { once: true });
  const reader = events.getReader();
  try {
    await waitForSocketOpen(socket, signal);
    signal.throwIfAborted();
    socket.addEventListener("error", fail);
  } catch (error) {
    close();
    reader.releaseLock();
    throw error;
  }
  return {
    events: readerEvents(reader),
    send(event) {
      signal.throwIfAborted();
      if (ended) throw new Error("prototype_socket_closed");
      socket.send(JSON.stringify(event));
    },
    close,
  };
}
