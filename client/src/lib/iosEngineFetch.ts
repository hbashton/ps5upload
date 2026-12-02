/**
 * iOS WKWebView's fetch to the app's own 127.0.0.1 engine listener fails on some devices even
 * though the listener and the native Tauri commands are healthy. Route ordinary requests to that
 * in-process engine through Tauri IPC instead. Non-engine URLs and streaming responses stay on
 * the browser's normal fetch path.
 */

import { invoke } from "@tauri-apps/api/core";

import { isIOS } from "./platform";
import { isTauriEnv } from "./tauriEnv";
import { getEngineUrl } from "../state/engine";

interface EngineFetchReply {
  status: number;
  headers: [string, string][];
  bodyBase64: string;
}

const MAX_REQUEST_BYTES = 16 * 1024 * 1024;
const originalFetch = typeof window === "undefined" ? null : window.fetch.bind(window);
let installed = false;

function isCurrentEngineUrl(raw: string): boolean {
  try {
    const target = new URL(raw);
    const engine = new URL(getEngineUrl());
    return (
      target.protocol === "http:" &&
      target.origin === engine.origin &&
      (target.hostname === "127.0.0.1" || target.hostname === "localhost" || target.hostname === "[::1]")
    );
  } catch {
    return false;
  }
}

function encodeBase64(bytes: Uint8Array): string {
  let binary = "";
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, Math.min(i + step, bytes.length)));
  }
  return btoa(binary);
}

function decodeBase64(value: string): Uint8Array {
  const binary = atob(value);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function aborted(): DOMException {
  return new DOMException("The operation was aborted.", "AbortError");
}

async function throughIpc(request: Request): Promise<Response> {
  if (request.signal.aborted) throw aborted();
  const body = request.method === "GET" || request.method === "HEAD"
    ? new Uint8Array()
    : new Uint8Array(await request.arrayBuffer());
  // Large binary transfers already use native Tauri commands or a direct console connection.
  // Keep those off the JSON IPC channel, which is for the engine's smaller HTTP API calls.
  if (body.byteLength > MAX_REQUEST_BYTES) {
    throw new TypeError(`iOS engine request exceeds the ${MAX_REQUEST_BYTES / (1024 * 1024)} MiB IPC limit`);
  }

  const pending = invoke<EngineFetchReply>("engine_fetch", {
    method: request.method,
    url: request.url,
    headers: [
      ...Array.from(request.headers.entries()),
      ["origin", window.location.origin],
      ["sec-fetch-site", "cross-site"],
    ],
    bodyBase64: body.byteLength ? encodeBase64(body) : null,
  });

  let reply: EngineFetchReply;
  reply = await new Promise<EngineFetchReply>((resolve, reject) => {
    const onAbort = () => reject(aborted());
    request.signal.addEventListener("abort", onAbort, { once: true });
    pending.then(resolve, reject).finally(() => request.signal.removeEventListener("abort", onAbort));
  });

  const bodyBytes = decodeBase64(reply.bodyBase64);
  const emptyStatus = reply.status === 204 || reply.status === 205 || reply.status === 304;
  return new Response(emptyStatus || request.method === "HEAD" || bodyBytes.length === 0 ? null : bodyBytes, {
    status: reply.status,
    headers: reply.headers,
  });
}

/** Install before React starts so existing `fetch(engineUrl + path)` calls use this path. */
export function installIosEngineFetch(): void {
  if (installed || !originalFetch || !isTauriEnv() || !isIOS()) return;
  installed = true;

  window.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    let request: Request;
    try {
      request = new Request(input, init);
    } catch {
      return originalFetch(input, init);
    }

    // Keep SSE and indefinite event streams on fetch; IPC currently carries complete responses.
    if (
      !isCurrentEngineUrl(request.url) ||
      request.headers.get("accept")?.includes("text/event-stream") ||
      new URL(request.url).pathname === "/mcp"
    ) {
      return originalFetch(input, init);
    }
    return throughIpc(request);
  }) as typeof window.fetch;
}
