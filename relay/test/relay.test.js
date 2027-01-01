import { test } from "node:test";
import assert from "node:assert/strict";

import {
  MemoryLimiter,
  buildValidateMessage,
  buildWakeMessage,
  classifyFcmError,
  isValidFcmToken,
  isValidPcId,
  isValidTicket,
  makeTicket,
  parseServiceAccount,
  signJwt,
  timingSafeEqual,
  tokenKey,
  verifyTicket,
} from "../src/lib.js";
import { createHandler } from "../src/index.js";

const SECRET = "test-secret-0123456789abcdefghijklmnopqrstuvwxyz";
const TOKEN = "fA1b2C3d4E5f6G7h8I9j0:APA91bTestTokenOnlyForUnitTests_abcdefghijklmnop-qrstuv";

async function fakeServiceAccount() {
  const pair = await crypto.subtle.generateKey(
    { name: "RSASSA-PKCS1-v1_5", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
    true,
    ["sign", "verify"],
  );
  const pkcs8 = new Uint8Array(await crypto.subtle.exportKey("pkcs8", pair.privateKey));
  let bin = "";
  for (const b of pkcs8) bin += String.fromCharCode(b);
  const pem = `-----BEGIN PRIVATE KEY-----\n${btoa(bin).replace(/(.{64})/g, "$1\n")}\n-----END PRIVATE KEY-----\n`;
  return {
    sa: { type: "service_account", project_id: "slipstream-test", client_email: "relay@slipstream-test.iam.gserviceaccount.com", private_key: pem },
    publicKey: pair.publicKey,
  };
}

/** Mock of Google's OAuth + FCM endpoints recording every send. */
function mockGoogle({ fcmStatus = 200, fcmBody = "{}" } = {}) {
  const sends = [];
  let oauthCalls = 0;
  const fetch = async (url, init) => {
    if (url === "https://oauth2.googleapis.com/token") {
      oauthCalls++;
      assert.match(init.body, /^grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=/);
      return new Response(JSON.stringify({ access_token: "ya29.test", expires_in: 3599 }), { status: 200 });
    }
    assert.equal(url, "https://fcm.googleapis.com/v1/projects/slipstream-test/messages:send");
    assert.equal(init.headers.authorization, "Bearer ya29.test");
    sends.push(JSON.parse(init.body));
    return new Response(fcmStatus === 200 ? JSON.stringify({ name: "projects/x/messages/1" }) : fcmBody, { status: fcmStatus });
  };
  return { fetch, sends, oauthCalls: () => oauthCalls };
}

function post(path, body, headers = {}) {
  return new Request(`https://relay.example${path}`, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

async function env(extra = {}) {
  const { sa } = await fakeServiceAccount();
  return { TICKET_SECRET: SECRET, FCM_SERVICE_ACCOUNT: JSON.stringify(sa), ...extra };
}

test("validation accepts real-looking values and rejects junk", () => {
  assert.ok(isValidFcmToken(TOKEN));
  assert.ok(!isValidFcmToken("short"));
  assert.ok(!isValidFcmToken("x".repeat(4097)));
  assert.ok(!isValidFcmToken(`${TOKEN} space`));
  assert.ok(!isValidFcmToken(42));
  assert.ok(isValidPcId("dev-0123456789abcdef"));
  assert.ok(!isValidPcId(""));
  assert.ok(!isValidPcId("Punit's PC"));
  assert.ok(!isValidPcId("a".repeat(65)));
  assert.ok(!isValidTicket("abc"));
  assert.ok(!isValidTicket("a".repeat(43) + "="));
});

test("tickets are deterministic HMACs bound to the secret and token", async () => {
  const t1 = await makeTicket(SECRET, TOKEN);
  assert.equal(t1.length, 43);
  assert.ok(isValidTicket(t1));
  assert.equal(await makeTicket(SECRET, TOKEN), t1);
  assert.notEqual(await makeTicket(SECRET + "x", TOKEN), t1);
  assert.notEqual(await makeTicket(SECRET, TOKEN + "x"), t1);
  assert.ok(await verifyTicket(SECRET, TOKEN, t1));
  assert.ok(!(await verifyTicket(SECRET, TOKEN + "x", t1)));
  assert.ok(!(await verifyTicket(SECRET + "x", TOKEN, t1)));
  const flipped = (t1[0] === "A" ? "B" : "A") + t1.slice(1);
  assert.ok(!(await verifyTicket(SECRET, TOKEN, flipped)));
  await assert.rejects(() => makeTicket("too-short", TOKEN));
});

test("timingSafeEqual and tokenKey", async () => {
  assert.ok(timingSafeEqual("abc", "abc"));
  assert.ok(!timingSafeEqual("abc", "abd"));
  assert.ok(!timingSafeEqual("abc", "abcd"));
  const k = await tokenKey(TOKEN);
  assert.equal(k.length, 22);
  assert.ok(!k.includes(TOKEN.slice(0, 10)));
});

test("wake payload carries only the wake flag and pairing id", () => {
  const m = buildWakeMessage(TOKEN, "dev-1");
  assert.deepEqual(m, {
    message: {
      token: TOKEN,
      data: { t: "wake", p: "dev-1" },
      android: { priority: "HIGH", ttl: "604800s" },
    },
  });
  assert.equal(m.message.notification, undefined);
  assert.deepEqual(Object.keys(m.message.data).sort(), ["p", "t"]);
  const v = buildValidateMessage(TOKEN);
  assert.equal(v.validate_only, true);
  assert.equal(v.message.android, undefined);
});

test("FCM errors map to gone / project_mismatch / rate_limited / error", () => {
  const unreg = JSON.stringify({ error: { status: "NOT_FOUND", details: [{ errorCode: "UNREGISTERED" }] } });
  assert.equal(classifyFcmError(404, unreg), "gone");
  assert.equal(classifyFcmError(400, JSON.stringify({ error: { status: "INVALID_ARGUMENT" } })), "gone");
  // The relay's service account is from another Firebase project than the app: a setup error,
  // not a dead token (the PC must keep the registration, the phone must not give up for good).
  assert.equal(classifyFcmError(403, JSON.stringify({ error: { details: [{ errorCode: "SENDER_ID_MISMATCH" }] } })), "project_mismatch");
  assert.equal(classifyFcmError(429, ""), "rate_limited");
  assert.equal(classifyFcmError(503, "not json"), "error");
});

test("service account parsing and JWT signing", async () => {
  const { sa, publicKey } = await fakeServiceAccount();
  assert.throws(() => parseServiceAccount("{"));
  assert.throws(() => parseServiceAccount({ client_email: "x" }));
  const parsed = parseServiceAccount(JSON.stringify(sa));
  const jwt = await signJwt(parsed, 1_700_000_000);
  const [h, c, s] = jwt.split(".");
  const dec = (x) => JSON.parse(Buffer.from(x, "base64url").toString());
  assert.deepEqual(dec(h), { alg: "RS256", typ: "JWT" });
  assert.equal(dec(c).iss, sa.client_email);
  assert.equal(dec(c).scope, "https://www.googleapis.com/auth/firebase.messaging");
  assert.equal(dec(c).exp, 1_700_000_000 + 3600);
  const ok = await crypto.subtle.verify(
    "RSASSA-PKCS1-v1_5",
    publicKey,
    Buffer.from(s, "base64url"),
    new TextEncoder().encode(`${h}.${c}`),
  );
  assert.ok(ok);
});

test("memory limiter is a bounded fixed window", async () => {
  let t = 0;
  const l = new MemoryLimiter(2, 1000, 2).binding(() => t);
  assert.equal((await l.limit({ key: "a" })).success, true);
  assert.equal((await l.limit({ key: "a" })).success, true);
  assert.equal((await l.limit({ key: "a" })).success, false);
  assert.equal((await l.limit({ key: "b" })).success, true);
  // Table full of live windows: a third key is refused instead of growing memory.
  assert.equal((await l.limit({ key: "c" })).success, false);
  t = 1000;
  assert.equal((await l.limit({ key: "a" })).success, true);
  assert.equal((await l.limit({ key: "c" })).success, true);
});

test("register validates with FCM, then returns a verifiable ticket", async () => {
  const g = mockGoogle();
  const handle = createHandler({ fetch: g.fetch });
  const e = await env();
  const res = await handle(post("/v1/register", { token: TOKEN }, { "cf-connecting-ip": "203.0.113.5" }), e);
  assert.equal(res.status, 200);
  const body = await res.json();
  assert.equal(body.v, 1);
  assert.ok(await verifyTicket(SECRET, TOKEN, body.ticket));
  assert.equal(g.sends.length, 1);
  assert.equal(g.sends[0].validate_only, true);

  // A token FCM does not know gets no ticket.
  const dead = mockGoogle({ fcmStatus: 404, fcmBody: JSON.stringify({ error: { details: [{ errorCode: "UNREGISTERED" }] } }) });
  const res2 = await createHandler({ fetch: dead.fetch })(post("/v1/register", { token: TOKEN }), e);
  assert.equal(res2.status, 400);
  assert.deepEqual(await res2.json(), { error: "bad_token" });

  // A relay whose service account is from another Firebase project says so (no ticket, no 400).
  const mismatch = mockGoogle({ fcmStatus: 403, fcmBody: JSON.stringify({ error: { status: "PERMISSION_DENIED", details: [{ errorCode: "SENDER_ID_MISMATCH" }] } }) });
  const res4 = await createHandler({ fetch: mismatch.fetch })(post("/v1/register", { token: TOKEN }), e);
  assert.equal(res4.status, 502);
  assert.deepEqual(await res4.json(), { error: "fcm_project_mismatch" });
  const wake4 = await createHandler({ fetch: mismatch.fetch })(post("/v1/wake", { token: TOKEN, ticket: await makeTicket(SECRET, TOKEN), pc: "dev-1" }), e);
  assert.equal(wake4.status, 502, "a project mismatch must not make the PC forget the registration (410)");

  // Validation can be switched off (e.g. local testing without Google).
  const none = mockGoogle();
  const res3 = await createHandler({ fetch: none.fetch })(post("/v1/register", { token: TOKEN }), { ...e, VALIDATE_ON_REGISTER: "0" });
  assert.equal(res3.status, 200);
  assert.equal(none.sends.length, 0);
});

test("wake needs a valid ticket and sends exactly the wake payload", async () => {
  const g = mockGoogle();
  const handle = createHandler({ fetch: g.fetch });
  const e = await env();
  const ticket = await makeTicket(SECRET, TOKEN);

  const bad = await handle(post("/v1/wake", { token: TOKEN, ticket: await makeTicket(SECRET, TOKEN + "z"), pc: "dev-1" }), e);
  assert.equal(bad.status, 403);
  assert.equal(g.sends.length, 0);

  const malformed = await handle(post("/v1/wake", { token: TOKEN, ticket, pc: "has space" }), e);
  assert.equal(malformed.status, 400);

  const ok = await handle(post("/v1/wake", { token: TOKEN, ticket, pc: "dev-1" }), e);
  assert.equal(ok.status, 200);
  assert.deepEqual(g.sends, [buildWakeMessage(TOKEN, "dev-1")]);

  // The Google access token is cached across requests.
  await handle(post("/v1/wake", { token: TOKEN, ticket, pc: "dev-1" }), e);
  assert.equal(g.oauthCalls(), 1);
});

test("wake rate limit per token uses the binding when present", async () => {
  const g = mockGoogle();
  const keys = [];
  let allowed = 1;
  const binding = { limit: async ({ key }) => { keys.push(key); return { success: allowed-- > 0 }; } };
  const handle = createHandler({ fetch: g.fetch });
  const e = await env({ WAKE_LIMITER: binding });
  const ticket = await makeTicket(SECRET, TOKEN);
  assert.equal((await handle(post("/v1/wake", { token: TOKEN, ticket, pc: "dev-1" }), e)).status, 200);
  const limited = await handle(post("/v1/wake", { token: TOKEN, ticket, pc: "dev-1" }), e);
  assert.equal(limited.status, 429);
  assert.equal(g.sends.length, 1);
  assert.equal(keys[0], keys[1]);
  assert.ok(keys[0].startsWith("wake:"));
  assert.ok(!keys[0].includes(TOKEN));
});

test("fallback in-memory limiter caps wakes per token", async () => {
  const g = mockGoogle();
  const handle = createHandler({ fetch: g.fetch });
  const e = await env();
  const token = TOKEN + "fallback";
  const ticket = await makeTicket(SECRET, token);
  const statuses = [];
  for (let i = 0; i < 8; i++) statuses.push((await handle(post("/v1/wake", { token, ticket, pc: "dev-1" }), e)).status);
  assert.deepEqual(statuses, [200, 200, 200, 200, 200, 200, 429, 429]);
});

test("dead tokens are reported as 410 so the PC forgets them", async () => {
  const g = mockGoogle({ fcmStatus: 404, fcmBody: JSON.stringify({ error: { details: [{ errorCode: "UNREGISTERED" }] } }) });
  const handle = createHandler({ fetch: g.fetch });
  const e = await env();
  const token = TOKEN + "gone";
  const res = await handle(post("/v1/wake", { token, ticket: await makeTicket(SECRET, token), pc: "dev-1" }), e);
  assert.equal(res.status, 410);
  assert.deepEqual(await res.json(), { error: "token_gone" });
});

test("bodies, methods and configuration are checked", async () => {
  const handle = createHandler({ fetch: mockGoogle().fetch });
  const e = await env();
  assert.equal((await handle(post("/v1/wake", "{not json"), e)).status, 400);
  assert.equal((await handle(post("/v1/wake", "[]"), e)).status, 400);
  assert.equal((await handle(post("/v1/wake", "x".repeat(9000)), e)).status, 413);
  assert.equal((await handle(post("/nope", {}), e)).status, 404);
  assert.equal((await handle(new Request("https://relay.example/v1/wake"), e)).status, 404);
  assert.equal((await handle(post("/v1/wake", {}), {})).status, 503);
  const root = await handle(new Request("https://relay.example/"), e);
  assert.deepEqual(await root.json(), { service: "slipstream-wake", v: 1 });
});

test("a body without a declared length is read only up to the limit", async () => {
  let pulled = 0;
  const endless = new ReadableStream({
    pull(controller) {
      pulled += 1024;
      if (pulled > 1024 * 1024) controller.close();
      else controller.enqueue(new Uint8Array(1024).fill(32));
    },
  });
  const request = new Request("https://relay.example/v1/wake", { method: "POST", body: endless, duplex: "half" });
  const res = await createHandler()(request, { TICKET_SECRET: SECRET, FCM_SERVICE_ACCOUNT: "{}" });
  assert.equal(res.status, 413);
  assert.ok(pulled < 64 * 1024, `read ${pulled} bytes`);
});
