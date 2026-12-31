import { describe, test, before, after } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { WebSocket } from "ws";
import { unstable_startWorker } from "wrangler";

import {
  CLOSE_MALFORMED,
  CLOSE_REPLACED,
  CLOSE_TOO_BIG,
  CLOSE_TOO_FAST,
  MAX_BINARY_BYTES,
  MAX_CONNECTIONS,
  MAX_TEXT_BYTES,
  bytesToHex,
  hexToBytes,
} from "../src/lib.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const fixture = JSON.parse(readFileSync(resolve(__dirname, "../../docs/fixtures/hub.json"), "utf8"));

const SEALED_A = fixture.sealed[0].b;
const SEALED_B = fixture.sealed[1].b;

let ipSeq = 1;
function nextIp() {
  const n = ipSeq++;
  return `198.51.${Math.floor(n / 250) % 256}.${(n % 250) + 1}`;
}

function makeSecret(tag) {
  return `${tag}_0123456789abcdefghijklmnopqrstuvwxyzABCDEF`.slice(0, 43);
}

function makeAddr(n) {
  return n.toString(16).padStart(32, "0");
}

class Client {
  constructor(ws) {
    this.ws = ws;
    this.queue = [];
    this.waiters = [];
    this.closed = new Promise((resolve) => {
      ws.on("close", (code, reason) => resolve({ code, reason: reason.toString() }));
    });
    ws.on("error", () => {});
    ws.on("message", (data, isBinary) => {
      const item = isBinary ? { binary: true, data: new Uint8Array(data) } : { binary: false, data: JSON.parse(data.toString()) };
      if (this.waiters.length > 0) this.waiters.shift()(item);
      else this.queue.push(item);
    });
  }

  next(timeoutMs = 5000) {
    if (this.queue.length > 0) return Promise.resolve(this.queue.shift());
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const i = this.waiters.indexOf(onMsg);
        if (i >= 0) this.waiters.splice(i, 1);
        reject(new Error(`timed out waiting for message after ${timeoutMs}ms`));
      }, timeoutMs);
      const onMsg = (item) => {
        clearTimeout(timer);
        resolve(item);
      };
      this.waiters.push(onMsg);
    });
  }

  async nextJson(timeoutMs = 5000) {
    const m = await this.next(timeoutMs);
    assert.equal(m.binary, false, "expected text JSON frame");
    return m.data;
  }

  async nextBinary(timeoutMs = 5000) {
    const m = await this.next(timeoutMs);
    assert.equal(m.binary, true, "expected binary frame");
    return m.data;
  }

  sendJson(obj) {
    this.ws.send(JSON.stringify(obj));
  }

  async closeAndWait(code = 1000) {
    if (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING) {
      this.ws.close(code);
    }
    return this.closed;
  }
}

describe("slipstream-hub integration (local Worker runtime)", () => {
  let worker;
  let httpBase;
  let wsBase;
  const openClients = new Set();

  before(async () => {
    worker = await unstable_startWorker({
      config: resolve(__dirname, "../wrangler.toml"),
      dev: { server: { port: 0 }, inspector: false, logLevel: "none" },
    });
    const u = await worker.url;
    httpBase = u.href.replace(/\/$/, "");
    wsBase = httpBase.replace(/^http/, "ws");
  });

  after(async () => {
    for (const c of openClients) {
      try {
        c.ws.terminate();
      } catch {}
    }
    openClients.clear();
    if (worker) await worker.dispose();
  });

  function connect(secret, address, extraHeaders = {}) {
    return new Promise((resolve, reject) => {
      const headers = {
        authorization: `Bearer ${secret}`,
        "x-slipstream-address": address,
        "cf-connecting-ip": nextIp(),
        ...extraHeaders,
      };
      const ws = new WebSocket(`${wsBase}/v1/connect`, { headers });
      const client = new Client(ws);
      ws.once("open", () => {
        openClients.add(client);
        client.closed.then(() => openClients.delete(client));
        resolve(client);
      });
      ws.once("unexpected-response", (_, res) => {
        let body = "";
        res.on("error", () => {});
        res.on("data", (d) => (body += d));
        res.on("end", () => {
          ws.terminate();
          reject(Object.assign(new Error(`HTTP ${res.statusCode}`), { status: res.statusCode, body }));
        });
      });
      ws.once("error", (err) => reject(err));
    });
  }

  test("GET / returns service info and HTTP validation rejects bad upgrades/headers", async () => {
    const root = await fetch(`${httpBase}/`);
    assert.equal(root.status, 200);
    assert.deepEqual(await root.json(), { service: "slipstream-hub", v: 1 });

    assert.equal((await fetch(`${httpBase}/unknown`)).status, 404);
    assert.equal((await fetch(`${httpBase}/v1/connect`, { method: "POST" })).status, 404);
    assert.equal((await fetch(`${httpBase}/v1/connect`)).status, 426);

    const secret = makeSecret("hdr");
    const addr = makeAddr(0xabcdef);
    for (const bad of [
      { authorization: "" },
      { authorization: `Basic ${secret}` },
      { authorization: `Bearer ${secret.slice(0, 42)}` },
      { authorization: `Bearer ${secret}=` },
      { "x-slipstream-address": "" },
      { "x-slipstream-address": addr.toUpperCase() },
      { "x-slipstream-address": "short" },
    ]) {
      await assert.rejects(() => connect(secret, addr, bad), (err) => err.status === 400);
    }
  });

  test("hello with online & now, on/off notices (clean and unclean), no duplicate off", async () => {
    const secret = makeSecret("presence");
    const a = makeAddr(10);
    const b = makeAddr(11);
    const c = makeAddr(12);

    const beforeMs = Date.now();
    const wsA = await connect(secret, a);
    const helloA = await wsA.nextJson();
    const afterMs = Date.now();
    assert.equal(helloA.t, "hello");
    assert.equal(helloA.v, 1);
    assert.deepEqual(helloA.online, []);
    assert.ok(helloA.now >= beforeMs - 1000 && helloA.now <= afterMs + 1000);

    const wsB = await connect(secret, b);
    const helloB = await wsB.nextJson();
    assert.deepEqual(helloB.online, [a]);
    assert.deepEqual(await wsA.nextJson(), { t: "on", id: b });

    const wsC = await connect(secret, c);
    const helloC = await wsC.nextJson();
    assert.deepEqual(helloC.online.sort(), [a, b].sort());
    assert.deepEqual(await wsA.nextJson(), { t: "on", id: c });
    assert.deepEqual(await wsB.nextJson(), { t: "on", id: c });

    // Clean close of B
    await wsB.closeAndWait(1000);
    assert.deepEqual(await wsA.nextJson(), { t: "off", id: b });
    assert.deepEqual(await wsC.nextJson(), { t: "off", id: b });

    // Abrupt/unclean drop of C
    wsC.ws.terminate();
    assert.deepEqual(await wsA.nextJson(), { t: "off", id: c });

    // Verify no duplicate `off` arrives
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(wsA.queue.length, 0);

    await wsA.closeAndWait();
  });

  test("broadcast, addressed, unknown recipient -> off, from cannot be forged, unknown t/fields ignored", async () => {
    const secret = makeSecret("relay");
    const a = makeAddr(20);
    const b = makeAddr(21);
    const c = makeAddr(22);
    const ghost = makeAddr(29);

    const wsA = await connect(secret, a);
    await wsA.nextJson();
    const wsB = await connect(secret, b);
    await wsB.nextJson();
    await wsA.nextJson();
    const wsC = await connect(secret, c);
    await wsC.nextJson();
    await wsA.nextJson();
    await wsB.nextJson();

    // Unknown `t` is silently ignored
    wsA.sendJson({ t: "future_type", payload: 123 });

    // Broadcast with forged `from` and unknown field
    wsA.sendJson({ t: "msg", from: b, b: SEALED_A, extra: "ignored" });
    assert.deepEqual(await wsB.nextJson(), { t: "msg", from: a, b: SEALED_A });
    assert.deepEqual(await wsC.nextJson(), { t: "msg", from: a, b: SEALED_A });

    // Addressed to B only, with forged `from`
    wsA.sendJson({ t: "msg", from: c, to: b, b: SEALED_B, extra: true });
    assert.deepEqual(await wsB.nextJson(), { t: "msg", from: a, to: b, b: SEALED_B });

    // Addressed to offline recipient -> `off` back to sender
    wsA.sendJson({ t: "msg", to: ghost, b: SEALED_B });
    assert.deepEqual(await wsA.nextJson(), { t: "off", id: ghost });

    // Sender never received its own broadcast; C never received B's direct message
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(wsA.queue.length, 0);
    assert.equal(wsC.queue.length, 0);

    await Promise.all([wsA.closeAndWait(), wsB.closeAndWait(), wsC.closeAndWait()]);
  });

  test("binary frame swaps 16-byte address and unknown binary recipient returns off", async () => {
    const secret = makeSecret("binary");
    const a = makeAddr(30);
    const b = makeAddr(31);
    const ghost = makeAddr(39);

    const wsA = await connect(secret, a);
    await wsA.nextJson();
    const wsB = await connect(secret, b);
    await wsB.nextJson();
    await wsA.nextJson();

    const payload = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
    const frame = new Uint8Array(16 + payload.length);
    frame.set(hexToBytes(b), 0);
    frame.set(payload, 16);
    wsA.ws.send(frame);

    const recv = await wsB.nextBinary();
    assert.equal(bytesToHex(recv.subarray(0, 16)), a);
    assert.deepEqual(Array.from(recv.subarray(16)), Array.from(payload));

    const badFrame = new Uint8Array(20);
    badFrame.set(hexToBytes(ghost), 0);
    wsA.ws.send(badFrame);
    assert.deepEqual(await wsA.nextJson(), { t: "off", id: ghost });

    await Promise.all([wsA.closeAndWait(), wsB.closeAndWait()]);
  });

  test("two rooms with different secrets are completely isolated", async () => {
    const a = makeAddr(40);
    const b = makeAddr(41);
    const ws1 = await connect(makeSecret("room1"), a);
    const ws2 = await connect(makeSecret("room2"), b);
    assert.deepEqual((await ws1.nextJson()).online, []);
    assert.deepEqual((await ws2.nextJson()).online, []);

    ws1.sendJson({ t: "msg", b: SEALED_A });
    ws1.sendJson({ t: "msg", to: b, b: SEALED_B });
    assert.deepEqual(await ws1.nextJson(), { t: "off", id: b });

    await new Promise((r) => setTimeout(r, 60));
    assert.equal(ws2.queue.length, 0);

    await Promise.all([ws1.closeAndWait(), ws2.closeAndWait()]);
  });

  test("same address replaces old socket with 4001 and is announced again", async () => {
    const secret = makeSecret("replace");
    const a = makeAddr(50);
    const b = makeAddr(51);

    const wsA1 = await connect(secret, a);
    await wsA1.nextJson();
    const wsB = await connect(secret, b);
    await wsB.nextJson();
    await wsA1.nextJson();

    const wsA2 = await connect(secret, a);
    const helloA2 = await wsA2.nextJson();
    assert.deepEqual(helloA2.online, [b]);

    const closedA1 = await wsA1.closed;
    assert.equal(closedA1.code, CLOSE_REPLACED);

    // B introduces itself again to whoever comes back.
    assert.deepEqual(await wsB.nextJson(), { t: "off", id: a });
    assert.deepEqual(await wsB.nextJson(), { t: "on", id: a });

    // Give time for any erroneous `off` from A1's close to arrive at B, then verify B can still message A2.
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(wsB.queue.length, 0);

    wsB.sendJson({ t: "msg", to: a, b: SEALED_B });
    assert.deepEqual(await wsA2.nextJson(), { t: "msg", from: b, to: a, b: SEALED_B });

    // When A2 actually disconnects, B does get `off`.
    await wsA2.closeAndWait();
    assert.deepEqual(await wsB.nextJson(), { t: "off", id: a });
    await wsB.closeAndWait();
  });

  test("protocol ping receives automatic pong", async () => {
    const wsA = await connect(makeSecret("ping"), makeAddr(60));
    await wsA.nextJson();
    const pong = await new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error("pong timeout")), 3000);
      wsA.ws.once("pong", (data) => {
        clearTimeout(t);
        resolve(data.toString());
      });
      wsA.ws.ping("hb-1");
    });
    assert.equal(pong, "hb-1");
    await wsA.closeAndWait();
  });

  test("close codes for malformed (4002), too big (1009) and too fast (4008)", async () => {
    const secret = makeSecret("limits");

    const malformedCases = [
      "{not json",
      "[]",
      JSON.stringify({ t: 123 }),
      JSON.stringify({ t: "msg", to: "INVALID", b: SEALED_A }),
      JSON.stringify({ t: "msg", to: null, b: SEALED_A }),
      JSON.stringify({ t: "msg", b: "short" }),
      JSON.stringify({ t: "msg", b: "A".repeat(39) + "_" }),
    ];
    for (let i = 0; i < malformedCases.length; i++) {
      const c = await connect(secret, makeAddr(70 + i));
      await c.nextJson();
      c.ws.send(malformedCases[i]);
      assert.equal((await c.closed).code, CLOSE_MALFORMED);
    }

    // Binary too short (< 17 bytes) -> 4002
    {
      const c = await connect(secret, makeAddr(80));
      await c.nextJson();
      c.ws.send(new Uint8Array(16));
      assert.equal((await c.closed).code, CLOSE_MALFORMED);
    }

    // Text > 256 KiB -> 1009 (ASCII)
    {
      const c = await connect(secret, makeAddr(81));
      await c.nextJson();
      c.ws.send("a".repeat(MAX_TEXT_BYTES + 1));
      assert.equal((await c.closed).code, CLOSE_TOO_BIG);
    }

    // Text > 256 KiB -> 1009 (multi-byte UTF-8)
    {
      const c = await connect(secret, makeAddr(82));
      await c.nextJson();
      c.ws.send("\u00fc".repeat(MAX_TEXT_BYTES / 2 + 1));
      assert.equal((await c.closed).code, CLOSE_TOO_BIG);
    }

    // Binary > 1 MiB + 64 KiB -> 1009
    {
      const c = await connect(secret, makeAddr(83));
      await c.nextJson();
      c.ws.send(new Uint8Array(MAX_BINARY_BYTES + 1));
      assert.equal((await c.closed).code, CLOSE_TOO_BIG);
    }

    // Text rate limit: 60 allowed in 10s, 61st -> 4008
    {
      const sender = await connect(secret, makeAddr(84));
      await sender.nextJson();
      const receiver = await connect(secret, makeAddr(85));
      await receiver.nextJson();
      await sender.nextJson();

      for (let i = 0; i < 60; i++) {
        sender.sendJson({ t: "msg", to: makeAddr(85), b: SEALED_B });
      }
      for (let i = 0; i < 60; i++) {
        const m = await receiver.nextJson();
        assert.equal(m.t, "msg");
      }
      sender.sendJson({ t: "msg", to: makeAddr(85), b: SEALED_B });
      assert.equal((await sender.closed).code, CLOSE_TOO_FAST);
      assert.deepEqual(await receiver.nextJson(), { t: "off", id: makeAddr(84) });
      await receiver.closeAndWait();
    }

    // Binary messages count towards the same limit.
    {
      const sender = await connect(secret, makeAddr(88));
      await sender.nextJson();
      const frame = new Uint8Array(32);
      for (let i = 0; i < 61; i++) sender.ws.send(frame);
      assert.equal((await sender.closed).code, CLOSE_TOO_FAST);
    }
  });

  test("the forwarded text frame includes the sender within the size limit", async () => {
    const secret = makeSecret("text-boundary");
    const from = makeAddr(86);
    const to = makeAddr(87);
    const sender = await connect(secret, from);
    await sender.nextJson();
    const receiver = await connect(secret, to);
    await receiver.nextJson();
    await sender.nextJson();

    const envelopeBytes = JSON.stringify({ t: "msg", from, to, b: "" }).length;
    const bodyBytes = MAX_TEXT_BYTES - envelopeBytes;
    const b = "A".repeat(bodyBytes - bodyBytes % 4);
    sender.sendJson({ t: "msg", to, b });
    assert.deepEqual(await receiver.nextJson(), { t: "msg", from, to, b });

    sender.sendJson({ t: "msg", to, b: b + "AAAA" });
    const notice = await receiver.nextJson();
    assert.equal(notice.t, "off");
    assert.equal(notice.id, from);
    assert.equal((await sender.closed).code, CLOSE_TOO_BIG);
    await receiver.closeAndWait();
  });

  test("HTTP 429 on connect rate limit (> 30/min per IP) and full room (64 connections)", async () => {
    const rateSecret = makeSecret("ratelimit");
    const fixedIp = nextIp();
    for (let i = 0; i < 30; i++) {
      const c = await connect(rateSecret, makeAddr(100 + i), { "cf-connecting-ip": fixedIp });
      await c.nextJson();
      await c.closeAndWait();
    }
    await assert.rejects(
      () => connect(rateSecret, makeAddr(199), { "cf-connecting-ip": fixedIp }),
      (err) => err.status === 429,
    );

    // Full room: 64 simultaneous connections succeed, 65th distinct address gets 429.
    const fullSecret = makeSecret("fullroom");
    const roomClients = [];
    for (let i = 0; i < MAX_CONNECTIONS; i++) {
      const c = await connect(fullSecret, makeAddr(200 + i));
      const h = await c.nextJson();
      assert.equal(h.t, "hello");
      assert.equal(h.online.length, i);
      roomClients.push(c);
    }
    await assert.rejects(
      () => connect(fullSecret, makeAddr(200 + MAX_CONNECTIONS)),
      (err) => err.status === 429,
    );
    await Promise.all(roomClients.map((c) => c.closeAndWait()));
  });

  test("several messages arrive in order", async () => {
    const secret = makeSecret("order");
    const a = makeAddr(300);
    const b = makeAddr(301);

    const wsA = await connect(secret, a);
    await wsA.nextJson();
    const wsB = await connect(secret, b);
    await wsB.nextJson();
    await wsA.nextJson();

    const count = 25;
    const payloads = Array.from({ length: count }, (_, i) => {
      const buf = Buffer.alloc(32);
      buf.writeUInt32BE(i, 0);
      return buf.toString("base64");
    });
    for (const b64 of payloads) {
      wsA.sendJson({ t: "msg", to: b, b: b64 });
    }
    for (let i = 0; i < count; i++) {
      const m = await wsB.nextJson();
      assert.equal(m.from, a);
      assert.equal(m.to, b);
      assert.equal(m.b, payloads[i]);
    }

    await Promise.all([wsA.closeAndWait(), wsB.closeAndWait()]);
  });

  test("20 MiB binary stream between two sockets prints throughput", async () => {
    const secret = makeSecret("stream");
    const a = makeAddr(400);
    const b = makeAddr(401);
    const aBytes = hexToBytes(a);
    const bBytes = hexToBytes(b);

    const wsA = await connect(secret, a);
    await wsA.nextJson();
    const wsB = await connect(secret, b);
    await wsB.nextJson();
    await wsA.nextJson();

    const totalBytes = 20 * 1024 * 1024;
    const chunkPayload = 1024 * 1024; // 1 MiB payload + 16-byte address (within 1 MiB + 64 KiB limit)
    const chunks = totalBytes / chunkPayload;

    const template = new Uint8Array(16 + chunkPayload);
    template.set(bBytes, 0);
    for (let i = 16; i < template.length; i += 4096) template[i] = i & 0xff;

    let receivedBytes = 0;
    let receivedFrames = 0;
    const doneReceiving = new Promise((resolve, reject) => {
      const onMsg = (data, isBinary) => {
        if (!isBinary) return reject(new Error(`unexpected text frame: ${data}`));
        const view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        for (let i = 0; i < 16; i++) {
          if (view[i] !== aBytes[i]) return reject(new Error("sender address mismatch"));
        }
        if (view[16] !== (receivedFrames & 0xff)) {
          return reject(new Error(`frame out of order: got ${view[16]}, expected ${receivedFrames & 0xff}`));
        }
        receivedBytes += view.byteLength - 16;
        receivedFrames++;
        if (receivedFrames === chunks) {
          wsB.ws.off("message", onMsg);
          resolve();
        }
      };
      wsB.ws.removeAllListeners("message");
      wsB.ws.on("message", onMsg);
    });

    const t0 = performance.now();
    for (let i = 0; i < chunks; i++) {
      const frame = new Uint8Array(template);
      frame[16] = i & 0xff;
      await new Promise((resolve, reject) => wsA.ws.send(frame, (err) => (err ? reject(err) : resolve())));
    }
    await doneReceiving;
    const elapsedMs = performance.now() - t0;
    const mibPerSec = 20 / (elapsedMs / 1000);
    console.log(`20 MiB binary stream: ${mibPerSec.toFixed(1)} MiB/s (${elapsedMs.toFixed(0)} ms, ${chunks} x 1 MiB frames)`);

    assert.equal(receivedBytes, totalBytes);
    assert.equal(receivedFrames, chunks);

    await Promise.all([wsA.closeAndWait(), wsB.closeAndWait()]);
  });
});
