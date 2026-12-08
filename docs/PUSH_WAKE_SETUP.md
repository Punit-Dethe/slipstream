# Push wake setup (Slipstream)

Last updated: 2026-12-08. This replaces the 2026-12-04 "no FCM / cloud wake-ups" decision in [DIRECTION.md](DIRECTION.md) (owner-approved) and removes the retired always-on Instant receive foreground service and 15-minute idle polling.

Push wake lets the PC wake the Android app when it is closed, with **nothing running in the background while idle**. The PC tries the phone directly first. Only when the phone is not connected does it ask a tiny relay to send a **wake signal** through Firebase Cloud Messaging (FCM). The phone wakes for the transfer, connects over the LAN, receives everything pending with a progress notification, and stops immediately.

- **Only a wake signal goes through the cloud:** `{"t":"wake","p":"<pairing id>"}`. No file content, file names, text or device names.
- **No accounts or logins.** It uses the free tiers of Firebase and Cloudflare.
- **Zero idle background footprint.** No always-on foreground service, no ongoing idle notification, no boot auto-start, and no periodic background polling.
- **Graceful fallback when FCM is unavailable.** Without a relay URL, without `google-services.json`, or on a phone without Google Play services, Slipstream stays completely idle in the background and receives pending transfers whenever the user opens the app (and tells the user in Settings).

You do the four steps below once. Everything else is already in the repo.

## 1. Firebase project and Android app (free Spark plan)

1. Open <https://console.firebase.google.com>, click **Create a project** (for example `slipstream-wake`) and turn off Google Analytics. The Spark plan is free, and FCM is free on every plan.
2. In the project, click **Add app → Android**. Package name: `dev.cloudwind.app`. You can skip the SHA-1 field.
3. Download `google-services.json` and save it **outside the repo**, for example next to your release keystore:
   `C:\Users\<you>\secrets\slipstream\google-services.json`.
   Never commit it (`.gitignore` already blocks the name). It holds no secrets that grant sending rights, but it identifies your project.
4. Skip the "Add Firebase SDK" steps. The app already includes it.

## 2. Service-account key, used only as the relay's secret

FCM HTTP v1 needs a Google service account. Its key goes **only** into the relay's Cloudflare secrets, never into the PC app or the APK.

Recommended (least privilege):

1. Open <https://console.cloud.google.com>, select the Firebase project and go to **IAM & Admin → Service Accounts → Create service account**. Name it `slipstream-wake-relay`.
2. Grant the role **Firebase Cloud Messaging API Admin** (`roles/firebasecloudmessaging.admin`). Nothing else.
3. Open the account, go to **Keys → Add key → Create new key → JSON**, and save the file outside the repo, for example `C:\Users\<you>\secrets\slipstream\relay-sa.json`.
4. Check that **APIs & Services → Enabled APIs** lists **Firebase Cloud Messaging API**. It is on by default for new projects.

(Shortcut: Firebase console **Project settings → Service accounts → Generate new private key** also works, but that key has broad admin rights.)

## 3. Deploy the relay on a free Cloudflare account

You need Node 20+ and a free Cloudflare account. From the repo root in PowerShell:

```powershell
cd relay
npm install                       # installs wrangler locally (dev dependency only)
npm test                          # 13 unit tests, all offline
npx wrangler login                # opens the browser once

# The whole service-account JSON is one secret:
Get-Content C:\Users\<you>\secrets\slipstream\relay-sa.json -Raw | npx wrangler secret put FCM_SERVICE_ACCOUNT

# A random signing key for registration tickets (32 bytes):
node -e "console.log(require('crypto').randomBytes(32).toString('base64url'))" | npx wrangler secret put TICKET_SECRET

npx wrangler deploy
```

`wrangler deploy` prints the URL, for example `https://slipstream-wake.<your-subdomain>.workers.dev`. Check it:

```powershell
curl.exe https://slipstream-wake.<your-subdomain>.workers.dev/
# {"service":"slipstream-wake","v":1}
```

You can delete the local key file after `secret put`, or keep it with your other release secrets.

Don't rotate `TICKET_SECRET` casually. Rotating it invalidates every ticket, so each phone has to register again (this happens on its next FCM token rotation or a re-pair). Until then, wakes fail with `403` and the PC falls back to the normal checks.

## 4. Put the relay URL into Slipstream and build

**PC.** Use one of these:

- **Build default for everyone (recommended for releases):** set the URL at compile time:
  ```powershell
  $env:SLIPSTREAM_WAKE_RELAY_URL = "https://slipstream-wake.<your-subdomain>.workers.dev"
  cargo build --release -p cloudwind-agent --features shelf
  ```
- **Per PC (testing, or overriding the build default):** add it to `config.json` (Windows: `%USERPROFILE%\.config\cloudwind\config.json`) and restart Slipstream:
  ```json
  "slipstream_wake_relay_url": "https://slipstream-wake.<your-subdomain>.workers.dev"
  ```
  The empty string `""` turns push wake off on that PC, even if the build has a default.

**Android.** Build the release APK with both env vars set (same pattern as the keystore):

```powershell
$env:SLIPSTREAM_GOOGLE_SERVICES_JSON = "C:\Users\<you>\secrets\slipstream\google-services.json"
$env:SLIPSTREAM_WAKE_RELAY_URL = "https://slipstream-wake.<your-subdomain>.workers.dev"
cd android
.\gradlew.bat :app:assembleRelease
```

You can also use the Gradle properties `slipstream.googleServicesJson` and `slipstream.wakeRelayUrl`. If either value is missing, the APK still builds and runs with push wake off. If `SLIPSTREAM_GOOGLE_SERVICES_JSON` points to a missing file, the build fails, so you notice the typo.

How the app reads the file: instead of applying the google-services Gradle plugin (which only looks for the file inside `android/app/`), the build reads the JSON from your path. It turns the same four values the plugin would generate (app id, API key, project id, sender id) into `BuildConfig` fields, and the app starts Firebase from them. The file never enters the source tree or the build cache.

The phone and the PC must point at the **same** relay deployment, because tickets are signed by that relay.

## How it works

```mermaid
sequenceDiagram
    autonumber
    participant P as Phone (Slipstream app)
    participant R as slipstream-wake relay (Cloudflare Worker)
    participant G as FCM (Google)
    participant C as PC (Slipstream)

    Note over P,C: Registration (automatic)
    P->>G: get FCM token (Play services)
    P->>R: POST /v1/register {token}
    R->>G: validate_only dry run (proves the token is ours)
    R-->>P: {ticket = HMAC(TICKET_SECRET, token)}
    P->>C: LAN: POST /lan/v1/pair {…, push:{fcm_token, ticket}}<br/>or later PUT /lan/v1/push
    C->>C: store with the paired-device record

    Note over P,C: Wake (only when the phone isn't connected)
    C->>C: items ready in the phone's outbox
    C->>C: 3 s grace: did the open app fetch them?
    C->>R: POST /v1/wake {token, ticket, pc:<device id>}
    R->>R: verify HMAC, per-token rate limit
    R->>G: high-priority data {t:"wake", p:<device id>}, TTL 60 s
    G->>P: wake
    P->>P: short-lived dataSync FGS with transfer progress
    P->>C: LAN (pinned TLS): GET /outbox, download, ack
    C->>C: phone reached /outbox: wake episode ends
    P->>P: post result notification, remove progress, stop service
```

Text version:

```
register:  phone --token--> relay --dry run--> FCM ;  relay --ticket--> phone ;  phone --LAN pair / PUT push (WorkManager)--> PC
wake:      PC (items ready, phone silent 3 s) --token+ticket+pairing id--> relay --verify, rate limit--> FCM --{t:wake}--> phone
deliver:   phone --LAN, pinned TLS (dataSync FGS)--> PC : list, download, ack, stop  (nothing via the cloud)
no-fcm:    phone stays idle in background; transfers arrive when the app is opened
```

### Android architecture (idle-zero, transfer-only foreground work)

- **Idle state:** Nothing runs in the background. There is no persistent foreground service, no `BOOT_COMPLETED` receiver, no periodic 15-minute worker, and no ongoing notification.
- **FCM wake → short-lived `dataSync` foreground service:**
  - `SlipstreamMessagingService.onMessageReceived` validates pairing and device ID, then hands off immediately to `SlipstreamWakeService.start`.
  - On high-priority FCM wakes (an Android 12+ background-start exemption), `SlipstreamWakeService` runs as a `dataSync` foreground service (`FOREGROUND_SERVICE_DATA_SYNC`) and shows live transfer progress on the `transfer_progress` channel (`FOREGROUND_SERVICE_DEFERRED` for instant/empty wakes, determinate progress bar while downloading).
  - As soon as the queue is empty, the progress notification is removed and the service stops (`STOP_FOREGROUND_REMOVE` + `stopSelf()`). After receiving items, one 2-second grace poll avoids flapping on rapid back-to-back sends; empty queues stop immediately.
  - **Android 15 `dataSync` limits:** Every foreground run is tracked against the rolling 24-hour `FgBudget` ledger (5 h 30 m cap). If the daily budget is exhausted, FCM deprioritizes the wake to normal priority, or Android refuses foreground start, Slipstream falls back to an expedited one-shot `OutboxWorker` (`setExpedited` with `RUN_AS_NON_EXPEDITED_WORK_REQUEST`). `SlipstreamWakeService.onTimeout(startId, fgsType)` stops immediately and hands remaining work to `OutboxWorker`.
  - **Hard safety bounds:** 30 s PC-connect window while Wi-Fi wakes from Doze, 10 min per-pass cap, and 10.5 min hard stop.
- **User-initiated phone → PC sends:** Share sheet (`Quick Send to PC`, `Add to category`) and in-app Quick Send run as one-shot expedited WorkManager jobs (`SendWorker` / `OutboxWorker`) constrained to local Wi-Fi/Ethernet, promoting to `dataSync` foreground with live progress during active transfers and stopping as soon as the queue drains.
- **FCM token lifecycle:**
  - `SlipstreamPushRegisterWorker` (internet-constrained) obtains the FCM token and signed relay ticket on pairing, app start, and `onNewToken`.
  - `SlipstreamPushSyncWorker` (local Wi-Fi/Ethernet-constrained, exponential backoff) delivers new, rotated, or withdrawn registrations to `PUT`/`DELETE /lan/v1/push` — retrying later via WorkManager when the PC is offline, never via a service.
  - While notifications are off, the registration is withdrawn from the PC so the phone isn't woken for invisible transfers. Android 13+ requests `POST_NOTIFICATIONS` once after pairing.
- **When FCM is unavailable:** If the build has no `google-services.json`/relay URL or the phone lacks Google Play services, push wake stays off with no background fallback. Settings and the "From your PC" view inform the user to open Slipstream on home Wi-Fi to receive transfers.

### PC side

Wakes are coalesced: one wake covers every batch queued while it runs. Unanswered wakes back off at 30 s, 60 s, … up to 30 minutes, with at most 2 wakes per episode. Any phone contact resets the backoff. No thread runs and no HTTP client exists until a send is queued for a phone with a registration. Each wake episode runs on one short-lived thread that exits when it's done. The shelf and UI threads never wait on the network. The registration is stored with the paired phone in `paired_devices.json` and removed on unpair. Details: [LAN_PROTOCOL.md → Push wake](LAN_PROTOCOL.md#push-wake-slipstream-protocol-version-1).

## Abuse model and limits

- **The relay is stateless and holds the only sending credential.** A `/v1/wake` request needs a valid FCM token *and* a ticket that the relay itself signed for that exact token. Random or harvested tokens without a ticket are rejected with `403`, before any call to Google.
- **Tickets are only minted for real tokens of this Firebase project.** `/v1/register` runs an FCM `validate_only` dry run first. So the relay cannot be used as a generic FCM sender.
- **What an attacker can do with a stolen token and ticket** (taken from a paired PC or phone): send wakes to that one phone. A wake has no content, so the worst case is a brief "Receiving…" pass that finds nothing. Even that is capped:
  - **per token:** 6 wakes per minute (Cloudflare rate-limit binding `WAKE_LIMITER`, free plan);
  - **FCM itself:** 240 messages per minute and 5,000 per hour per device, with a collapse key, so queued wakes merge into one;
  - **the phone:** it ignores wakes whose pairing id isn't its own.
- **Registration flooding** is capped at 10 per minute per IP (`REGISTER_LIMITER`). If the bindings are missing (local dev), a bounded in-memory limiter applies instead.
- **Privacy.** Google and Cloudflare see that a wake was sent to an app instance, and when. They never see items, names, sizes or LAN addresses. The relay logs nothing, and its rate-limit keys are truncated SHA-256 hashes of the token.
- **Kill switch.** Set the PC's `slipstream_wake_relay_url` to `""`, or `wrangler delete` the worker. Phones and PCs fall back to the existing paths.

## Free-tier usage

| Resource | Free allowance | Slipstream use |
| --- | --- | --- |
| Cloudflare Workers requests | 100,000 per day | 1 per wake, plus 1 per token registration (rare: install, reinstall, token rotation). |
| Workers CPU | 10 ms per request | HMAC plus JSON is about 1 ms. RS256 signing of the Google token is a few ms, once per isolate per hour. Network waits don't count. |
| Workers rate limiting | Included on the free plan | Two bindings. |
| FCM | Free, no per-message cost; default 600,000 messages per minute per project | 1 message per wake. |

Realistic load: a wake happens only when the PC sends something while the phone's app is closed. A heavy user might send 20–50 batches a day like that, so 20–50 requests. At 100k requests a day, the free plan covers roughly **2,000–5,000 such users a day**. That is far above a personal or small-team install. If you ever reach the limit, the excess wakes fail and items wait in the PC outbox until the app is opened. Nothing breaks.

## Verify end to end

1. **Relay:**
   - `npm test` in `relay/` passes.
   - `curl.exe https://…workers.dev/` returns `{"service":"slipstream-wake","v":1}`.
   - Keep `npx wrangler tail` running in a second terminal to watch requests.
2. **Install and pair:**
   - Install the release APK built with both env vars, and pair with the QR code (or keep an existing pairing; the app registers on its next start).
   - Allow notifications.
   - After a minute, open `paired_devices.json` next to `config.json` (Windows: `%USERPROFILE%\.config\cloudwind\state\`). The phone's record should have a `slipstream_push` entry.
   - In `wrangler tail` you should see one `POST /v1/register`.
3. **Wake from idle:**
   - Swipe the app away and turn the screen off.
   - From the PC shelf, send a text or file to the phone.
   - Within about 3–6 seconds, `wrangler tail` shows `POST /v1/wake 200`, the phone shows transfer progress (for files) followed by the "From your PC" notification, and no running service or ongoing notification remains afterwards.
4. **Deep Doze** (USB debugging):
   ```powershell
   adb shell dumpsys deviceidle force-idle
   # send from the PC again; it should still arrive
   adb shell dumpsys deviceidle unforce
   ```
5. **Batch:** send 10 files at once. There should be one wake in `wrangler tail`, one in-place progress notification, and one completion notification when done.
6. **No cloud when connected:** open the app and send. There should be no `/v1/wake` in `wrangler tail`.
7. **Fallbacks:**
   - Set `"slipstream_wake_relay_url": ""` on the PC and restart. Sends stay queued on the PC and arrive when Slipstream is opened on the phone.
   - A debug APK built without the env vars runs with push wake off and shows the status in Settings.
8. **Phone logs:** `adb logcat -s SlipstreamWake SlipstreamPush CloudwindOutbox`.

## Files

- `relay/`: the `slipstream-wake` Worker:
  - `src/index.js`: routes;
  - `src/lib.js`: HMAC, validation, payloads, Google auth;
  - `test/`;
  - `wrangler.toml`: no secrets;
  - `README.md`.
- PC:
  - `crates/cloudwind-agent/src/push_wake.rs`;
  - registration storage in `paired_devices.rs`;
  - routes in `lan.rs`;
  - the outbox ready hook in `outbox.rs`;
  - the config key in `lib.rs`.
- Android:
  - `SlipstreamPush.kt`: Firebase init, token, ticket and sync;
  - `SlipstreamMessagingService.kt`;
  - `SlipstreamWakeService.kt`;
  - `core/…/SlipstreamWake.kt`;
  - `LanClient.kt`: `push`, `push_wake` and `setPushRegistration`;
  - `LanSession.kt`: sends the registration at pairing and on LAN contact.
