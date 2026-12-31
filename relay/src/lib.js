// Pure helpers for the slipstream-wake relay: validation, tickets, FCM payloads and auth.
// No Cloudflare-only APIs here, so `node --test` can exercise everything with WebCrypto.

/** Domain separation for tickets; bump the version to invalidate every ticket at once. */
export const TICKET_CONTEXT = "slipstream-wake/v1\n";
/**
 * As long as the computer keeps what waits for the phone (7 days). A phone that is off or restarting
 * otherwise hears of it only when the app is opened. A late wake finds nothing and ends at once.
 */
export const WAKE_TTL = "604800s";
/** Largest JSON body either endpoint accepts. */
export const MAX_BODY_BYTES = 8 * 1024;

const FCM_SCOPE = "https://www.googleapis.com/auth/firebase.messaging";
const TOKEN_URL = "https://oauth2.googleapis.com/token";

const enc = new TextEncoder();

/** FCM registration tokens are opaque; today they are ~160-200 chars of `[A-Za-z0-9_:-]`. */
export function isValidFcmToken(t) {
  return typeof t === "string" && t.length >= 20 && t.length <= 4096 && /^[A-Za-z0-9_:.\-]+$/.test(t);
}

/** A ticket is base64url(HMAC-SHA256) without padding: exactly 43 characters. */
export function isValidTicket(t) {
  return typeof t === "string" && /^[A-Za-z0-9_-]{43}$/.test(t);
}

/** Opaque PC-side id that tells the phone which pairing the wake is for (never a name). */
export function isValidPcId(p) {
  return typeof p === "string" && /^[A-Za-z0-9_-]{1,64}$/.test(p);
}

export function b64url(bytes) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let s = "";
  for (const b of u8) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function hmacKey(secret) {
  if (typeof secret !== "string" || secret.length < 32) {
    throw new Error("TICKET_SECRET must be at least 32 characters");
  }
  return crypto.subtle.importKey("raw", enc.encode(secret), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
}

/** ticket = base64url(HMAC-SHA256(secret, "slipstream-wake/v1\n" + token)). */
export async function makeTicket(secret, token) {
  const key = await hmacKey(secret);
  const mac = await crypto.subtle.sign("HMAC", key, enc.encode(TICKET_CONTEXT + token));
  return b64url(mac);
}

/** Constant-time comparison of equal-length ASCII strings. */
export function timingSafeEqual(a, b) {
  if (typeof a !== "string" || typeof b !== "string" || a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

export async function verifyTicket(secret, token, ticket) {
  if (!isValidFcmToken(token) || !isValidTicket(ticket)) return false;
  return timingSafeEqual(await makeTicket(secret, token), ticket);
}

/** Short, non-reversible key for rate limiting and logs (the raw token never leaves the request). */
export async function tokenKey(token) {
  const digest = await crypto.subtle.digest("SHA-256", enc.encode(token));
  return b64url(digest).slice(0, 22);
}

/**
 * The only thing the cloud ever carries: a wake flag and the opaque pairing id.
 * High priority so Android lets the app start a foreground service; no collapse_key so FCM's
 * 20-burst / 3-min collapsible throttle cannot silently delay or drop wakes (the PC already
 * coalesces wakes per episode).
 */
export function buildWakeMessage(token, pc) {
  return {
    message: {
      token,
      data: { t: "wake", p: pc },
      android: { priority: "HIGH", ttl: WAKE_TTL },
    },
  };
}

/** Dry run used at registration: proves the token belongs to this Firebase project. Nothing is delivered. */
export function buildValidateMessage(token) {
  return { validate_only: true, message: { token, data: { t: "check" } } };
}

export function parseServiceAccount(raw) {
  let sa;
  try {
    sa = typeof raw === "string" ? JSON.parse(raw) : raw;
  } catch {
    throw new Error("FCM_SERVICE_ACCOUNT is not valid JSON");
  }
  if (!sa || typeof sa.client_email !== "string" || typeof sa.private_key !== "string" || typeof sa.project_id !== "string") {
    throw new Error("FCM_SERVICE_ACCOUNT needs client_email, private_key and project_id");
  }
  return { client_email: sa.client_email, private_key: sa.private_key, project_id: sa.project_id };
}

function pemToPkcs8(pem) {
  const body = pem.replace(/-----BEGIN [^-]+-----/, "").replace(/-----END [^-]+-----/, "").replace(/\s+/g, "");
  const bin = atob(body);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

/** RS256 JWT assertion for Google's OAuth token endpoint (service-account flow). */
export async function signJwt(sa, nowSecs) {
  const header = { alg: "RS256", typ: "JWT" };
  const claims = { iss: sa.client_email, scope: FCM_SCOPE, aud: TOKEN_URL, iat: nowSecs, exp: nowSecs + 3600 };
  const input = `${b64url(enc.encode(JSON.stringify(header)))}.${b64url(enc.encode(JSON.stringify(claims)))}`;
  const key = await crypto.subtle.importKey(
    "pkcs8",
    pemToPkcs8(sa.private_key),
    { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = await crypto.subtle.sign("RSASSA-PKCS1-v1_5", key, enc.encode(input));
  return `${input}.${b64url(sig)}`;
}

export function tokenRequestBody(jwt) {
  return `grant_type=${encodeURIComponent("urn:ietf:params:oauth:grant-type:jwt-bearer")}&assertion=${jwt}`;
}

export { TOKEN_URL };

export function fcmSendUrl(projectId) {
  return `https://fcm.googleapis.com/v1/projects/${encodeURIComponent(projectId)}/messages:send`;
}

/**
 * Map an FCM HTTP v1 error to what the PC should do:
 * - "gone": the token is dead or malformed; the PC forgets it until the phone sends a new one.
 * - "project_mismatch": the token belongs to another Firebase project than the relay's service
 *   account (a relay setup error, docs/PUSH_WAKE_SETUP.md). Never "gone": every phone would look
 *   dead and the PCs would throw away good registrations.
 * - "rate_limited": back off.
 * - "error": transient; the PC backs off and the phone's periodic check covers it.
 */
export function classifyFcmError(status, bodyText) {
  let code = "";
  try {
    const body = JSON.parse(bodyText || "{}");
    const details = body?.error?.details;
    if (Array.isArray(details)) {
      for (const d of details) if (typeof d?.errorCode === "string") code = d.errorCode;
    }
    if (!code && typeof body?.error?.status === "string") code = body.error.status;
  } catch {
    // Not JSON: fall back to the status code.
  }
  if (code === "SENDER_ID_MISMATCH") return "project_mismatch";
  if (code === "UNREGISTERED" || status === 404) return "gone";
  // Our payload is fixed and valid, so INVALID_ARGUMENT means the token is malformed or stale.
  if (code === "INVALID_ARGUMENT" || status === 400) return "gone";
  if (code === "QUOTA_EXCEEDED" || status === 429) return "rate_limited";
  return "error";
}

/**
 * Cheap per-isolate fixed-window limiter. Used only when the Cloudflare rate-limit binding is
 * missing (local dev, tests). Bounded so a flood of distinct keys cannot grow memory.
 */
export class MemoryLimiter {
  constructor(limit, periodMs, maxKeys = 10_000) {
    this.limit = limit;
    this.periodMs = periodMs;
    this.maxKeys = maxKeys;
    this.windows = new Map();
  }

  /** Same shape as the Workers rate-limit binding: resolves to `{ success }`. */
  async limit_(key, nowMs) {
    let w = this.windows.get(key);
    if (!w || nowMs - w.start >= this.periodMs) {
      if (!w && this.windows.size >= this.maxKeys) {
        for (const [k, v] of this.windows) if (nowMs - v.start >= this.periodMs) this.windows.delete(k);
        if (this.windows.size >= this.maxKeys) return { success: false };
      }
      w = { start: nowMs, count: 0 };
      this.windows.set(key, w);
    }
    w.count++;
    return { success: w.count <= this.limit };
  }

  /** Adapter with the binding's call signature. */
  binding(now = () => Date.now()) {
    return { limit: ({ key }) => this.limit_(key, now()) };
  }
}
