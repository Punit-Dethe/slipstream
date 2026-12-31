// Room logic over the Durable Object WebSocket Hibernation API.
// All state needed across hibernation lives in each socket's attachment.
// No storage writes, no timers, no alarms, no logs.

import {
  CLOSE_REPLACED,
  CLOSE_TOO_BIG,
  CLOSE_TOO_FAST,
  MAX_CONNECTIONS,
  PROTOCOL_VERSION,
  checkRate,
  isValidAddress,
  parseTextFrame,
  rewriteBinaryFrame,
  withinTextLimit,
} from "./lib.js";

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}

function defaultPair() {
  const pair = new WebSocketPair();
  return [pair[0], pair[1]];
}

function defaultUpgradeResponse(client) {
  return new Response(null, { status: 101, webSocket: client });
}

export class RoomState {
  constructor(ctx, deps = {}) {
    this.ctx = ctx;
    this.now = deps.now ?? (() => Date.now());
    this.createPair = deps.createPair ?? defaultPair;
    this.upgradeResponse = deps.upgradeResponse ?? defaultUpgradeResponse;
    this.departed = new WeakSet();
  }

  _isDeparted(ws, att = ws.deserializeAttachment()) {
    return this.departed.has(ws) || !att || att.left === true;
  }

  _markDeparted(ws, att) {
    this.departed.add(ws);
    if (att && !att.left) {
      try {
        ws.serializeAttachment({ ...att, left: true });
      } catch {}
    }
  }

  _activeSockets() {
    const out = [];
    for (const ws of this.ctx.getWebSockets()) {
      const att = ws.deserializeAttachment();
      if (!this._isDeparted(ws, att)) out.push({ ws, att });
    }
    return out;
  }

  _findTarget(address) {
    for (const ws of this.ctx.getWebSockets(address)) {
      if (!this._isDeparted(ws)) return ws;
    }
    return null;
  }

  _send(ws, payload) {
    try {
      ws.send(payload);
      return true;
    } catch {
      return false;
    }
  }

  _broadcast(payload, excludeAddress) {
    for (const { ws, att } of this._activeSockets()) {
      if (att.address === excludeAddress) continue;
      if (!this._send(ws, payload)) this._kick(ws, 1011, "send failed");
    }
  }

  _notifyLeave(ws) {
    const att = ws.deserializeAttachment();
    if (this._isDeparted(ws, att)) return;
    this._markDeparted(ws, att);
    for (const other of this.ctx.getWebSockets(att.address)) {
      if (other !== ws && !this._isDeparted(other)) return;
    }
    this._broadcast(JSON.stringify({ t: "off", id: att.address }), att.address);
  }

  _kick(ws, code, reason) {
    this._notifyLeave(ws);
    try {
      ws.close(code, reason);
    } catch {}
  }

  async fetch(request) {
    if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return json(426, { error: "upgrade_required" });
    }
    const address = request.headers.get("x-slipstream-address");
    if (!isValidAddress(address)) {
      return json(400, { error: "bad_request" });
    }

    const active = this._activeSockets();
    const replaced = [];
    const others = [];
    for (const entry of active) {
      if (entry.att.address === address) replaced.push(entry);
      else others.push(entry);
    }
    if (others.length >= MAX_CONNECTIONS) {
      return json(429, { error: "room_full" });
    }

    const [client, server] = this.createPair();

    for (const { ws, att } of replaced) {
      this._markDeparted(ws, att);
      try {
        ws.close(CLOSE_REPLACED, "replaced");
      } catch {}
    }

    this.ctx.acceptWebSocket(server, [address]);
    server.serializeAttachment({ address, winStart: 0, winCount: 0, left: false });

    const onlineSet = new Set();
    for (const { att } of others) onlineSet.add(att.address);
    this._send(
      server,
      JSON.stringify({ t: "hello", v: PROTOCOL_VERSION, now: this.now(), online: Array.from(onlineSet) }),
    );

    // A device that changed its network comes back before its old connection is known to be dead.
    // It missed everything sent meanwhile, so the others have to introduce themselves again.
    const notices = replaced.length === 0 ? ["on"] : ["off", "on"];
    for (const { ws } of others) {
      for (const t of notices) {
        if (this._send(ws, JSON.stringify({ t, id: address }))) continue;
        this._kick(ws, 1011, "send failed");
        break;
      }
    }

    return this.upgradeResponse(client);
  }

  async webSocketMessage(ws, message) {
    const att = ws.deserializeAttachment();
    if (this._isDeparted(ws, att)) return;

    if (typeof message === "string" && !withinTextLimit(message)) {
      this._kick(ws, CLOSE_TOO_BIG, "too big");
      return;
    }
    const rate = checkRate(att, this.now());
    try {
      ws.serializeAttachment({ ...att, winStart: rate.winStart, winCount: rate.winCount });
    } catch {}
    if (!rate.allowed) {
      this._kick(ws, CLOSE_TOO_FAST, "too fast");
      return;
    }

    if (typeof message === "string") {
      const parsed = parseTextFrame(message);
      if (parsed.kind === "error") {
        this._kick(ws, parsed.code, parsed.reason);
        return;
      }
      if (parsed.kind === "ignore") return;

      const out =
        parsed.to !== undefined
          ? JSON.stringify({ t: "msg", from: att.address, to: parsed.to, b: parsed.b })
          : JSON.stringify({ t: "msg", from: att.address, b: parsed.b });
      if (!withinTextLimit(out)) {
        this._kick(ws, CLOSE_TOO_BIG, "too big");
        return;
      }

      if (parsed.to !== undefined) {
        const target = this._findTarget(parsed.to);
        if (!target) {
          this._send(ws, JSON.stringify({ t: "off", id: parsed.to }));
        } else if (!this._send(target, out)) {
          this._kick(target, 1011, "send failed");
        }
      } else {
        this._broadcast(out, att.address);
      }
      return;
    }

    const bin = rewriteBinaryFrame(message, att.address);
    if (bin.kind === "error") {
      this._kick(ws, bin.code, bin.reason);
      return;
    }
    const target = this._findTarget(bin.to);
    if (!target) {
      this._send(ws, JSON.stringify({ t: "off", id: bin.to }));
    } else if (!this._send(target, bin.frame)) {
      this._kick(target, 1011, "send failed");
    }
  }

  async webSocketClose(ws, code, reason) {
    this._notifyLeave(ws);
    if (code === 1006) return;
    try {
      if (code >= 1000 && code < 5000 && ![1004, 1005, 1006, 1015].includes(code)) {
        ws.close(code, reason);
      } else {
        ws.close();
      }
    } catch {}
  }

  async webSocketError(ws) {
    this._notifyLeave(ws);
    try {
      ws.close(1011, "error");
    } catch {}
  }
}
