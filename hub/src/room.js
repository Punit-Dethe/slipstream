import { DurableObject } from "cloudflare:workers";
import { RoomState } from "./room-state.js";

export class Room extends DurableObject {
  constructor(ctx, env) {
    super(ctx, env);
    this.state = new RoomState(ctx);
  }

  fetch(request) {
    return this.state.fetch(request);
  }

  webSocketMessage(ws, message) {
    return this.state.webSocketMessage(ws, message);
  }

  webSocketClose(ws, code, reason) {
    return this.state.webSocketClose(ws, code, reason);
  }

  webSocketError(ws) {
    return this.state.webSocketError(ws);
  }
}
