// slipstream-wake: a stateless Cloudflare Worker that turns "please wake phone X" from a
// Slipstream PC into a high-priority FCM data message carrying only {t:"wake", p:<pairing id>}.
// No KV, no database, no accounts. See README.md for the abuse model and docs/PUSH_WAKE_SETUP.md.

import {
  MAX_BODY_BYTES,
  MemoryLimiter,
  TOKEN_URL,
  buildValidateMessage,
  buildWakeMessage,
  classifyFcmError,
  fcmSendUrl,
  isValidFcmToken,
  isValidPcId,
  isValidTicket,
  makeTicket,
  parseServiceAccount,
  signJwt,
  tokenKey,
  tokenRequestBody,
  verifyTicket,
} from "./lib.js";

// Fallback limits (per isolate) when the rate-limit bindings are not configured.
const fallbackWake = new MemoryLimiter(6, 60_000);
const fallbackRegister = new MemoryLimiter(10, 60_000);

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}

async function readJson(request) {
  const declared = Number(request.headers.get("content-length") || "0");
  if (declared > MAX_BODY_BYTES) return { error: json(413, { error: "too_large" }) };
  // A body need not declare its length, so count what arrives and stop at the limit.
  const decoder = new TextDecoder();
  let text = "";
  let bytes = 0;
  for await (const chunk of request.body ?? []) {
    bytes += chunk.byteLength;
    if (bytes > MAX_BODY_BYTES) return { error: json(413, { error: "too_large" }) };
    text += decoder.decode(chunk, { stream: true });
  }
  text += decoder.decode();
  try {
    const body = JSON.parse(text);
    if (!body || typeof body !== "object" || Array.isArray(body)) throw new Error("not an object");
    return { body };
  } catch {
    return { error: json(400, { error: "bad_request" }) };
  }
}

/**
 * Builds the request handler. `deps` lets tests replace the network and clock.
 * @param {{ fetch?: typeof fetch, now?: () => number }} deps
 */
export function createHandler(deps = {}) {
  const doFetch = deps.fetch ?? ((...a) => fetch(...a));
  const now = deps.now ?? (() => Date.now());
  /** Google access token cached for this isolate (valid ~1 h; refreshed 5 min early). */
  let cached = { token: "", exp: 0, email: "" };

  function oauthCacheKey(sa) {
    return new Request(`https://slipstream-wake.internal/oauth/${encodeURIComponent(sa.project_id)}/${encodeURIComponent(sa.client_email)}`);
  }

  function workerCache() {
    return typeof caches !== "undefined" && caches && caches.default ? caches.default : null;
  }

  async function accessToken(sa) {
    const nowMs = now();
    if (cached.token && cached.email === sa.client_email && nowMs < cached.exp) return cached.token;
    const cache = workerCache();
    if (cache) {
      try {
        const hit = await cache.match(oauthCacheKey(sa));
        if (hit) {
          const data = await hit.json();
          if (data?.token && typeof data.exp === "number" && nowMs < data.exp) {
            cached = { token: data.token, exp: data.exp, email: sa.client_email };
            return cached.token;
          }
        }
      } catch {
        // Ignore cache read failures and mint a fresh token.
      }
    }
    const jwt = await signJwt(sa, Math.floor(nowMs / 1000));
    const res = await doFetch(TOKEN_URL, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: tokenRequestBody(jwt),
    });
    if (!res.ok) throw new Error(`oauth ${res.status}`);
    const body = await res.json();
    const ttl = Math.max(60, Number(body.expires_in) || 3600);
    const maxAge = Math.max(30, ttl - 300);
    cached = { token: body.access_token, exp: nowMs + maxAge * 1000, email: sa.client_email };
    if (cache) {
      try {
        await cache.put(
          oauthCacheKey(sa),
          new Response(JSON.stringify({ token: cached.token, exp: cached.exp }), {
            headers: { "content-type": "application/json", "cache-control": `private, max-age=${maxAge}` },
          }),
        );
      } catch {
        // Best-effort cache write.
      }
    }
    return cached.token;
  }

  async function sendFcm(env, message) {
    const sa = parseServiceAccount(env.FCM_SERVICE_ACCOUNT);
    const token = await accessToken(sa);
    const res = await doFetch(fcmSendUrl(sa.project_id), {
      method: "POST",
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      body: JSON.stringify(message),
    });
    if (res.ok) return "ok";
    if (res.status === 401) {
      cached = { token: "", exp: 0, email: "" };
      const cache = workerCache();
      if (cache) {
        try { await cache.delete(oauthCacheKey(sa)); } catch {}
      }
    }
    return classifyFcmError(res.status, await res.text());
  }

  function limiter(binding, fallback) {
    return binding && typeof binding.limit === "function" ? binding : fallback.binding(now);
  }

  async function register(request, env) {
    const { body, error } = await readJson(request);
    if (error) return error;
    const token = body.token;
    if (!isValidFcmToken(token)) return json(400, { error: "bad_token" });
    const ip = request.headers.get("cf-connecting-ip") || "unknown";
    const { success } = await limiter(env.REGISTER_LIMITER, fallbackRegister).limit({ key: `reg:${ip}` });
    if (!success) return json(429, { error: "rate_limited" });
    // Only mint tickets for real tokens of this Firebase project (dry run; nothing is delivered).
    if (env.VALIDATE_ON_REGISTER !== "0") {
      let outcome;
      try {
        outcome = await sendFcm(env, buildValidateMessage(token));
      } catch {
        return json(502, { error: "upstream" });
      }
      if (outcome === "gone") return json(400, { error: "bad_token" });
      if (outcome === "project_mismatch") return json(502, { error: "fcm_project_mismatch" });
      if (outcome === "rate_limited") return json(429, { error: "rate_limited" });
      if (outcome !== "ok") return json(502, { error: "upstream" });
    }
    return json(200, { v: 1, ticket: await makeTicket(env.TICKET_SECRET, token) });
  }

  async function wake(request, env) {
    const { body, error } = await readJson(request);
    if (error) return error;
    const { token, ticket, pc } = body;
    if (!isValidFcmToken(token) || !isValidTicket(ticket) || !isValidPcId(pc)) {
      return json(400, { error: "bad_request" });
    }
    if (!(await verifyTicket(env.TICKET_SECRET, token, ticket))) return json(403, { error: "bad_ticket" });
    const key = await tokenKey(token);
    const { success } = await limiter(env.WAKE_LIMITER, fallbackWake).limit({ key: `wake:${key}` });
    if (!success) return json(429, { error: "rate_limited" });
    let outcome;
    try {
      outcome = await sendFcm(env, buildWakeMessage(token, pc));
    } catch {
      return json(502, { error: "upstream" });
    }
    switch (outcome) {
      case "ok":
        return json(200, { ok: true });
      case "gone":
        return json(410, { error: "token_gone" });
      case "rate_limited":
        return json(429, { error: "rate_limited" });
      case "project_mismatch":
        return json(502, { error: "fcm_project_mismatch" });
      default:
        return json(502, { error: "upstream" });
    }
  }

  return async function handle(request, env) {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/") {
      return json(200, { service: "slipstream-wake", v: 1 });
    }
    if (request.method !== "POST") return json(404, { error: "not_found" });
    if (!env.TICKET_SECRET || !env.FCM_SERVICE_ACCOUNT) return json(503, { error: "not_configured" });
    try {
      if (url.pathname === "/v1/register") return await register(request, env);
      if (url.pathname === "/v1/wake") return await wake(request, env);
    } catch {
      return json(500, { error: "internal" });
    }
    return json(404, { error: "not_found" });
  };
}

const handler = createHandler();

export default {
  fetch(request, env) {
    return handler(request, env);
  },
};
