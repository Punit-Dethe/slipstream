import { createHandler } from "./handler.js";

export { Room } from "./room.js";

const handler = createHandler();

export default {
  fetch(request, env) {
    return handler(request, env);
  },
};
