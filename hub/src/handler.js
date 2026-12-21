// Stateless HTTP/WebSocket front-door handler for slipstream-hub.
// Kept free of Cloudflare-only imports so unit tests can run it directly in Node.

import {
  CONNECT_RATE_LIMIT,
  CONNECT_RATE_WINDOW_MS,
  MemoryLimiter,
  PROTOCOL_VERSION,
  isAllowedTransport,
  isValidAddress,
  parseBearerSecret,
  roomIdForSecret,
} from "./lib.js";

const fallbackConnect = new MemoryLimiter(CONNECT_RATE_LIMIT, CONNECT_RATE_WINDOW_MS);

function json(status, body, extraHeaders = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store", ...extraHeaders },
  });
}

export function createHandler(deps = {}) {
  const now = deps.now ?? (() => Date.now());
  const fallback = deps.fallbackLimiter ?? fallbackConnect;

  function limiter(env) {
    const b = env?.CONNECT_LIMITER;
    return b && typeof b.limit === "function" ? b : fallback.binding(now);
  }

  return async function handle(request, env) {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/") {
      return json(200, { service: "slipstream-hub", v: PROTOCOL_VERSION });
    }
    if (request.method !== "GET" || url.pathname !== "/v1/connect") {
      return json(404, { error: "not_found" });
    }
    if (!isAllowedTransport(url)) {
      return json(426, { error: "tls_required" });
    }
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return json(426, { error: "upgrade_required" }, { upgrade: "websocket" });
    }

    const secret = parseBearerSecret(request.headers.get("authorization"));
    const address = request.headers.get("x-slipstream-address");
    if (!secret || !address || !isValidAddress(address)) {
      return json(400, { error: "bad_request" });
    }

    const ip = request.headers.get("cf-connecting-ip") || "unknown";
    const { success } = await limiter(env).limit({ key: `connect:${ip}` });
    if (!success) {
      return json(429, { error: "rate_limited" });
    }

    const room = await roomIdForSecret(secret);
    const id = env.ROOM.idFromName(room);
    const stub = env.ROOM.get(id);
    const doRequest = new Request("https://room.internal/connect", {
      method: "GET",
      headers: {
        upgrade: "websocket",
        "x-slipstream-address": address,
      },
    });
    return stub.fetch(doRequest);
  };
}
