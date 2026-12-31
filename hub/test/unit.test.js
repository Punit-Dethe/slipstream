import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

import {
  CLOSE_MALFORMED,
  CLOSE_REPLACED,
  CLOSE_TOO_BIG,
  CLOSE_TOO_FAST,
  MAX_BINARY_BYTES,
  MAX_TEXT_BYTES,
  MemoryLimiter,
  bytesToHex,
  checkRate,
  hexToBytes,
  isAllowedTransport,
  isValidAddress,
  isValidSealedBase64,
  parseBearerSecret,
  parseTextFrame,
  rewriteBinaryFrame,
  roomIdForSecret,
  withinTextLimit,
} from "../src/lib.js";
import { createHandler } from "../src/handler.js";
import { RoomState } from "../src/room-state.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const fixture = JSON.parse(readFileSync(resolve(__dirname, "../../docs/fixtures/hub.json"), "utf8"));

const SECRET = fixture.room_secret;
const ADDR_A = fixture.devices[0].address;
const ADDR_B = fixture.devices[1].address;
const SEALED_BROADCAST = fixture.sealed[0].b;
const SEALED_DIRECT = fixture.sealed[1].b;

test("fixture values match contract validation and room derivation", async () => {
  assert.equal(parseBearerSecret(`Bearer ${SECRET}`), SECRET);
  assert.equal(await roomIdForSecret(SECRET), fixture.room);
  for (const d of fixture.devices) assert.ok(isValidAddress(d.address));
  for (const s of fixture.sealed) assert.ok(isValidSealedBase64(s.b));
});

test("header and transport validation", () => {
  assert.ok(isAllowedTransport(new URL("https://hub.example/v1/connect")));
  assert.ok(isAllowedTransport(new URL("http://localhost:8787/v1/connect")));
  assert.ok(isAllowedTransport(new URL("http://127.0.0.1:8787/v1/connect")));
  assert.ok(isAllowedTransport(new URL("http://[::1]:8787/v1/connect")));
  assert.ok(!isAllowedTransport(new URL("http://hub.example/v1/connect")));

  assert.equal(parseBearerSecret(`Bearer ${"A".repeat(43)}`), "A".repeat(43));
  assert.equal(parseBearerSecret(null), null);
  assert.equal(parseBearerSecret(`Basic ${SECRET}`), null);
  assert.equal(parseBearerSecret(`Bearer ${SECRET}=`), null);
  assert.equal(parseBearerSecret(`Bearer ${SECRET.slice(0, 42)}`), null);
  assert.equal(parseBearerSecret(`Bearer  ${SECRET}`), null);
  assert.equal(parseBearerSecret(`Bearer ${"a".repeat(42)}+`), null);

  assert.ok(isValidAddress("0123456789abcdef0123456789abcdef"));
  assert.ok(!isValidAddress("0123456789ABCDEF0123456789abcdef"));
  assert.ok(!isValidAddress("0123456789abcdef"));
  assert.ok(!isValidAddress("g".repeat(32)));
  assert.ok(!isValidAddress(123));
});

test("base64 sealed payload validation", () => {
  const min28 = Buffer.alloc(28, 7).toString("base64");
  assert.equal(min28.length, 40);
  assert.ok(isValidSealedBase64(min28));
  assert.ok(isValidSealedBase64(Buffer.alloc(29).toString("base64")));
  assert.ok(isValidSealedBase64(Buffer.alloc(30).toString("base64")));
  assert.ok(!isValidSealedBase64(Buffer.alloc(27).toString("base64")));
  assert.ok(!isValidSealedBase64(min28.slice(0, 39)));
  assert.ok(!isValidSealedBase64("A".repeat(37) + "==="));
  assert.ok(!isValidSealedBase64("A".repeat(20) + "=" + "A".repeat(19)));
  assert.ok(!isValidSealedBase64("A".repeat(39) + "_"));
  assert.ok(!isValidSealedBase64("A".repeat(39) + "-"));
});

test("text frame parsing, limits and UTF-8 byte counting", () => {
  const ok = parseTextFrame(JSON.stringify({ t: "msg", to: ADDR_B, b: SEALED_DIRECT, extra: 1, from: ADDR_B }));
  assert.deepEqual(ok, { kind: "msg", to: ADDR_B, b: SEALED_DIRECT });

  const broadcast = parseTextFrame(JSON.stringify({ t: "msg", b: SEALED_BROADCAST }));
  assert.deepEqual(broadcast, { kind: "msg", to: undefined, b: SEALED_BROADCAST });

  assert.deepEqual(parseTextFrame(JSON.stringify({ t: "future", x: 1 })), { kind: "ignore" });
  assert.equal(parseTextFrame("{").code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame("[]").code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame("null").code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame(JSON.stringify({ t: 1 })).code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame(JSON.stringify({ t: "msg", to: "bad", b: SEALED_DIRECT })).code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame(JSON.stringify({ t: "msg", to: null, b: SEALED_DIRECT })).code, CLOSE_MALFORMED);
  assert.equal(parseTextFrame(JSON.stringify({ t: "msg", b: "short" })).code, CLOSE_MALFORMED);

  assert.ok(withinTextLimit("a".repeat(MAX_TEXT_BYTES)));
  assert.ok(!withinTextLimit("a".repeat(MAX_TEXT_BYTES + 1)));
  // Multi-byte UTF-8: 2 bytes per char -> 131,073 chars = 262,146 bytes > 262,144
  assert.ok(withinTextLimit("\u00fc".repeat(MAX_TEXT_BYTES / 2)));
  assert.ok(!withinTextLimit("\u00fc".repeat(MAX_TEXT_BYTES / 2 + 1)));
  assert.equal(parseTextFrame("a".repeat(MAX_TEXT_BYTES + 1)).code, CLOSE_TOO_BIG);
});

test("binary frame validation and 16-byte address swap", () => {
  const payload = new Uint8Array([9, 8, 7, 6]);
  const buf = new ArrayBuffer(16 + payload.length);
  const view = new Uint8Array(buf);
  view.set(hexToBytes(ADDR_B), 0);
  view.set(payload, 16);

  const res = rewriteBinaryFrame(buf, ADDR_A);
  assert.equal(res.kind, "binary");
  assert.equal(res.to, ADDR_B);
  assert.equal(bytesToHex(res.frame.subarray(0, 16)), ADDR_A);
  assert.deepEqual(Array.from(res.frame.subarray(16)), [9, 8, 7, 6]);

  assert.equal(rewriteBinaryFrame(new ArrayBuffer(0), ADDR_A).code, CLOSE_MALFORMED);
  assert.equal(rewriteBinaryFrame(new ArrayBuffer(16), ADDR_A).code, CLOSE_MALFORMED);
  assert.equal(rewriteBinaryFrame(new ArrayBuffer(MAX_BINARY_BYTES + 1), ADDR_A).code, CLOSE_TOO_BIG);
  assert.equal(rewriteBinaryFrame(new ArrayBuffer(MAX_BINARY_BYTES), ADDR_A).kind, "binary");
});

test("text rate window allows 60 in 10s, blocks 61st, resets after 10s", () => {
  let att = { winStart: 0, winCount: 0 };
  for (let i = 0; i < 60; i++) {
    const r = checkRate(att, 1000 + i);
    assert.equal(r.allowed, true);
    att = { winStart: r.winStart, winCount: r.winCount };
  }
  assert.equal(checkRate(att, 10_999).allowed, false);
  const reset = checkRate(att, 11_000);
  assert.equal(reset.allowed, true);
  assert.equal(reset.winCount, 1);
});

test("MemoryLimiter bounds keys and resets after period", async () => {
  let t = 0;
  const lim = new MemoryLimiter(2, 1000, 2).binding(() => t);
  assert.equal((await lim.limit({ key: "1" })).success, true);
  assert.equal((await lim.limit({ key: "1" })).success, true);
  assert.equal((await lim.limit({ key: "1" })).success, false);
  assert.equal((await lim.limit({ key: "2" })).success, true);
  assert.equal((await lim.limit({ key: "3" })).success, false);
  t = 1000;
  assert.equal((await lim.limit({ key: "3" })).success, true);
});

test("HTTP handler enforces TLS, WebSocket upgrade, headers, rate limit and never forwards secret", async () => {
  const forwarded = [];
  const env = {
    ROOM: {
      idFromName(name) {
        return `id:${name}`;
      },
      get(id) {
        return {
          async fetch(req) {
            forwarded.push({ id, url: req.url, auth: req.headers.get("authorization"), addr: req.headers.get("x-slipstream-address") });
            return new Response("ok", { status: 200 });
          },
        };
      },
    },
  };
  let now = 1000;
  const handle = createHandler({ now: () => now, fallbackLimiter: new MemoryLimiter(2, 60_000) });

  const root = await handle(new Request("https://hub.example/"), env);
  assert.equal(root.status, 200);
  assert.deepEqual(await root.json(), { service: "slipstream-hub", v: 1 });

  assert.equal((await handle(new Request("https://hub.example/other"), env)).status, 404);
  assert.equal((await handle(new Request("https://hub.example/v1/connect", { method: "POST" }), env)).status, 404);

  const plainHttp = await handle(
    new Request("http://hub.example/v1/connect", {
      headers: { upgrade: "websocket", authorization: `Bearer ${SECRET}`, "x-slipstream-address": ADDR_A },
    }),
    env,
  );
  assert.equal(plainHttp.status, 426);
  assert.ok(!(await plainHttp.text()).includes(SECRET));

  const notWs = await handle(
    new Request("https://hub.example/v1/connect", {
      headers: { authorization: `Bearer ${SECRET}`, "x-slipstream-address": ADDR_A },
    }),
    env,
  );
  assert.equal(notWs.status, 426);

  const badAuth = await handle(
    new Request("https://hub.example/v1/connect", {
      headers: { upgrade: "websocket", authorization: "Bearer leaked-secret-token", "x-slipstream-address": ADDR_A },
    }),
    env,
  );
  assert.equal(badAuth.status, 400);
  assert.ok(!(await badAuth.text()).includes("leaked-secret-token"));

  const mkValid = (ip = "198.51.100.1") =>
    new Request("https://hub.example/v1/connect", {
      headers: {
        upgrade: "websocket",
        authorization: `Bearer ${SECRET}`,
        "x-slipstream-address": ADDR_A,
        "cf-connecting-ip": ip,
      },
    });

  assert.equal((await handle(mkValid(), env)).status, 200);
  assert.equal((await handle(mkValid(), env)).status, 200);
  assert.equal((await handle(mkValid(), env)).status, 429);
  assert.equal(forwarded.length, 2);
  assert.equal(forwarded[0].id, `id:${fixture.room}`);
  assert.equal(forwarded[0].auth, null);
  assert.ok(!forwarded[0].url.includes(SECRET));
  assert.equal(forwarded[0].addr, ADDR_A);
});

function createFakeCtx() {
  const entries = [];
  return {
    acceptWebSocket(ws, tags = []) {
      entries.push({ ws, tags: [...tags] });
    },
    getWebSockets(tag) {
      return entries
        .filter((e) => (tag === undefined ? true : e.tags.includes(tag)))
        .map((e) => e.ws);
    },
    remove(ws) {
      const i = entries.findIndex((e) => e.ws === ws);
      if (i >= 0) entries.splice(i, 1);
    },
  };
}

function createFakeSocket() {
  let attachment = null;
  const sent = [];
  const closes = [];
  return {
    sent,
    closes,
    serializeAttachment(v) {
      attachment = structuredClone(v);
    },
    deserializeAttachment() {
      return structuredClone(attachment);
    },
    send(data) {
      sent.push(data);
    },
    close(code, reason) {
      closes.push({ code, reason });
    },
  };
}

test("RoomState handles hibernation, error+close without double off, and 1006 unclean close", async () => {
  const ctx = createFakeCtx();
  let t = 1_700_000_000_000;
  const makeRoom = () =>
    new RoomState(ctx, {
      now: () => t,
      createPair() {
        const s = createFakeSocket();
        return [s, s];
      },
      upgradeResponse(client) {
        return { status: 101, client };
      },
    });

  let room = makeRoom();
  const rA = await room.fetch(
    new Request("https://room.internal/connect", { headers: { upgrade: "websocket", "x-slipstream-address": ADDR_A } }),
  );
  const wsA = rA.client;
  const rB = await room.fetch(
    new Request("https://room.internal/connect", { headers: { upgrade: "websocket", "x-slipstream-address": ADDR_B } }),
  );
  const wsB = rB.client;

  // Simulate hibernation: discard RoomState instance completely and rehydrate from ctx + attachments.
  room = makeRoom();
  wsA.sent.length = 0;
  wsB.sent.length = 0;

  // Error followed by close must send `off` only once.
  await room.webSocketError(wsB);
  await room.webSocketClose(wsB, 1011, "error");
  assert.deepEqual(
    wsA.sent.map((m) => JSON.parse(m)),
    [{ t: "off", id: ADDR_B }],
  );
  ctx.remove(wsB);

  // Reconnect B, replace B with B2, then hibernate and fire delayed close on old B: no `off` for B!
  const rB1 = await room.fetch(
    new Request("https://room.internal/connect", { headers: { upgrade: "websocket", "x-slipstream-address": ADDR_B } }),
  );
  const wsB1 = rB1.client;
  wsA.sent.length = 0;
  const rB2 = await room.fetch(
    new Request("https://room.internal/connect", { headers: { upgrade: "websocket", "x-slipstream-address": ADDR_B } }),
  );
  const wsB2 = rB2.client;
  assert.equal(wsB1.closes[0].code, CLOSE_REPLACED);
  assert.deepEqual(
    wsA.sent.map((m) => JSON.parse(m)),
    [{ t: "off", id: ADDR_B }, { t: "on", id: ADDR_B }],
  );
  wsA.sent.length = 0;

  room = makeRoom();
  await room.webSocketClose(wsB1, CLOSE_REPLACED, "replaced");
  assert.deepEqual(wsA.sent, []);
  ctx.remove(wsB1);

  // Unclean close (1006) on B2: sends `off` once and does not send a close reply back on wsB2.
  await room.webSocketClose(wsB2, 1006, "");
  assert.deepEqual(
    wsA.sent.map((m) => JSON.parse(m)),
    [{ t: "off", id: ADDR_B }],
  );
  assert.deepEqual(wsB2.closes, []);

  // Rate limit state survives hibernation on wsA.
  room = makeRoom();
  for (let i = 0; i < 60; i++) {
    await room.webSocketMessage(wsA, JSON.stringify({ t: "noop" }));
  }
  room = makeRoom();
  await room.webSocketMessage(wsA, JSON.stringify({ t: "noop" }));
  assert.equal(wsA.closes[0].code, CLOSE_TOO_FAST);
});
