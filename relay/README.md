# slipstream-wake

A stateless Cloudflare Worker (free plan) that lets a Slipstream PC wake a paired Android phone through Firebase Cloud Messaging. The only thing it ever sends is the FCM data message `{"t":"wake","p":"<pairing id>"}`. Items always move over the LAN. Owner setup, flow diagram, verification and free-tier numbers: [docs/PUSH_WAKE_SETUP.md](../docs/PUSH_WAKE_SETUP.md).

No KV, D1, R2, Durable Objects or other paid features. The only state is a cached Google access token in each isolate's memory.

## Endpoints

| Route | Body | Replies |
| --- | --- | --- |
| `GET /` | | `200 {"service":"slipstream-wake","v":1}` |
| `POST /v1/register` | `{"token":"<fcm token>"}` | `200 {"v":1,"ticket":"…"}`; `400 bad_token` (malformed, or FCM rejects it in a `validate_only` dry run); `429 rate_limited`; `502 fcm_project_mismatch` (the service account is from another Firebase project than the app); `502 upstream` |
| `POST /v1/wake` | `{"token","ticket","pc"}` | `200 {"ok":true}`; `400 bad_request`; `403 bad_ticket`; `410 token_gone` (FCM says the token is dead, so the PC forgets it); `429 rate_limited`; `502 fcm_project_mismatch` (setup error: the PC keeps the registration); `502 upstream` |

Without both secrets every `POST` returns `503 not_configured`. Bodies over 8 KiB return `413`.

`ticket = base64url(HMAC-SHA256(TICKET_SECRET, "slipstream-wake/v1\n" + token))`. The phone gets it at registration and hands `{token, ticket}` to its PC over the LAN. `/v1/wake` checks the HMAC before doing anything else, so the relay never sends to a token it did not register.

The wake is sent with Android priority `HIGH` (needed so the app may start a foreground service on Android 12+), `ttl: "604800s"` (7 days, as long as the computer keeps the item) and no `collapse_key`.

## Secrets and config

- `FCM_SERVICE_ACCOUNT` (secret): the full service-account JSON key. Least privilege: role `roles/firebasecloudmessaging.admin` only.
- `TICKET_SECRET` (secret): 32+ random characters. Rotating it invalidates every phone's ticket.
- `VALIDATE_ON_REGISTER` (var, default `"1"`): `"0"` skips the FCM dry run (local testing only).
- `WAKE_LIMITER` / `REGISTER_LIMITER`: Workers rate-limit bindings. Wakes are limited to 6 per minute per token (keyed by a truncated SHA-256 of the token) and registrations to 10 per minute per IP. If a binding is missing, a bounded in-memory limiter applies instead.

`wrangler.toml` contains no secrets. Set them with `npx wrangler secret put <NAME>`.

## Abuse model

- **Unauthenticated callers** can reach both endpoints, but:
  - `/v1/wake` rejects anything without a ticket that this relay signed for that exact token (`403`, before any call to Google);
  - `/v1/register` only signs tokens that FCM confirms belong to this Firebase project;
  - so the relay is not a generic push sender.
- **Someone holding a real `{token, ticket}`** (copied off a paired PC or phone) can only wake that one phone, and the wake carries no content:
  - the relay limits it to 6 wakes per minute per token;
  - FCM's per-device limits apply on top, and the collapse key merges queued wakes;
  - the phone ignores wakes whose pairing id isn't its own, and its wake pass stops after 30 seconds if no PC answers.
- **Google and Cloudflare** see the timing of wakes to an app instance, and nothing else. The relay doesn't log tokens or bodies.

## Develop and test

```sh
npm test            # node --test, no network: HMAC, validation, payloads, JWT signing, limits, routes with a mocked Google
npx wrangler dev    # local run; put secrets in .dev.vars (gitignored)
npx wrangler deploy
```
