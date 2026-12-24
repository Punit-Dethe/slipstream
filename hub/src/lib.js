// Pure helpers and protocol constants for slipstream-hub (docs/HUB.md).
// No Cloudflare-only APIs here, so `node --test` can exercise everything directly.

export const PROTOCOL_VERSION = 1;
export const MAX_CONNECTIONS = 64;
export const MAX_TEXT_BYTES = 256 * 1024;
export const MAX_BINARY_BYTES = 1024 * 1024 + 64 * 1024;
export const ADDRESS_BYTES = 16;
export const MIN_BINARY_BYTES = ADDRESS_BYTES + 1;
export const MIN_SEALED_B64_LEN = 40; // 28 bytes (12-byte nonce + 16-byte GCM tag) in standard base64

export const TEXT_RATE_LIMIT = 60;
export const TEXT_RATE_WINDOW_MS = 10_000;
export const CONNECT_RATE_LIMIT = 30;
export const CONNECT_RATE_WINDOW_MS = 60_000;

export const CLOSE_TOO_BIG = 1009;
export const CLOSE_REPLACED = 4001;
export const CLOSE_MALFORMED = 4002;
export const CLOSE_TOO_FAST = 4008;

const enc = new TextEncoder();
const HEX = Array.from({ length: 256 }, (_, i) => i.toString(16).padStart(2, "0"));

export function isLocalhost(hostname) {
  return hostname === "localhost" || hostname === "127.0.0.1" || hostname === "[::1]" || hostname === "::1";
}

export function isAllowedTransport(url) {
  return url.protocol === "https:" || url.protocol === "wss:" || isLocalhost(url.hostname);
}

/** Extracts a 43-char unpadded base64url room secret from `Authorization: Bearer <secret>`. */
export function parseBearerSecret(header) {
  if (typeof header !== "string") return null;
  const m = /^Bearer ([A-Za-z0-9_-]{43})$/.exec(header);
  return m ? m[1] : null;
}

/** A device address is 32 lowercase hex characters (16 bytes). */
export function isValidAddress(addr) {
  return typeof addr === "string" && /^[0-9a-f]{32}$/.test(addr);
}

export function bytesToHex(bytes) {
  let out = "";
  for (let i = 0; i < bytes.length; i++) out += HEX[bytes[i]];
  return out;
}

export function hexToBytes(hex) {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

/** Room id = lowercase hex SHA-256 of the room secret as sent. */
export async function roomIdForSecret(secret) {
  const digest = await crypto.subtle.digest("SHA-256", enc.encode(secret));
  return bytesToHex(new Uint8Array(digest));
}

export function withinTextLimit(text) {
  if (typeof text !== "string") return false;
  if (text.length > MAX_TEXT_BYTES) return false;
  if (text.length * 3 <= MAX_TEXT_BYTES) return true;
  return enc.encode(text).byteLength <= MAX_TEXT_BYTES;
}

/** Standard base64 of at least 28 bytes (12-byte nonce + 16-byte tag), padded to a multiple of 4. */
export function isValidSealedBase64(b) {
  if (typeof b !== "string" || b.length < MIN_SEALED_B64_LEN || b.length % 4 !== 0) return false;
  let end = b.length;
  if (b.endsWith("==")) end -= 2;
  else if (b.endsWith("=")) end -= 1;
  for (let i = 0; i < end; i++) {
    const c = b.charCodeAt(i);
    const ok =
      (c >= 65 && c <= 90) ||
      (c >= 97 && c <= 122) ||
      (c >= 48 && c <= 57) ||
      c === 43 ||
      c === 47;
    if (!ok) return false;
  }
  return true;
}

/**
 * Validates an incoming text frame.
 * Returns `{ kind: "msg", to, b }`, `{ kind: "ignore" }`, or `{ kind: "error", code, reason }`.
 */
export function parseTextFrame(text) {
  if (!withinTextLimit(text)) return { kind: "error", code: CLOSE_TOO_BIG, reason: "too big" };
  let msg;
  try {
    msg = JSON.parse(text);
  } catch {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  if (!msg || typeof msg !== "object" || Array.isArray(msg) || typeof msg.t !== "string") {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  if (msg.t !== "msg") return { kind: "ignore" };
  if (msg.to !== undefined && !isValidAddress(msg.to)) {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  if (!isValidSealedBase64(msg.b)) {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  return { kind: "msg", to: msg.to, b: msg.b };
}

/**
 * Validates an incoming binary frame and swaps the leading 16-byte recipient address
 * with the sender's 16-byte address in place.
 */
export function rewriteBinaryFrame(message, senderHex) {
  let view;
  if (message instanceof ArrayBuffer) {
    view = new Uint8Array(message);
  } else if (ArrayBuffer.isView(message)) {
    view = new Uint8Array(message.buffer, message.byteOffset, message.byteLength);
  } else {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  if (view.byteLength > MAX_BINARY_BYTES) {
    return { kind: "error", code: CLOSE_TOO_BIG, reason: "too big" };
  }
  if (view.byteLength < MIN_BINARY_BYTES) {
    return { kind: "error", code: CLOSE_MALFORMED, reason: "malformed" };
  }
  const to = bytesToHex(view.subarray(0, ADDRESS_BYTES));
  view.set(hexToBytes(senderHex), 0);
  return { kind: "binary", to, frame: view };
}

/** Fixed-window rate check for incoming messages, text and binary together (60 per 10 seconds). */
export function checkRate(att, nowMs) {
  if (!att.winStart || nowMs - att.winStart >= TEXT_RATE_WINDOW_MS) {
    return { allowed: true, winStart: nowMs, winCount: 1 };
  }
  const winCount = att.winCount + 1;
  return { allowed: winCount <= TEXT_RATE_LIMIT, winStart: att.winStart, winCount };
}

/**
 * Bounded per-isolate fixed-window limiter used only when the Cloudflare rate-limit
 * binding is missing (local unit tests).
 */
export class MemoryLimiter {
  constructor(limit, periodMs, maxKeys = 10_000) {
    this.limit = limit;
    this.periodMs = periodMs;
    this.maxKeys = maxKeys;
    this.windows = new Map();
  }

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

  binding(now = () => Date.now()) {
    return { limit: ({ key }) => this.limit_(key, now()) };
  }
}
