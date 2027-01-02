# Velvet HTTP and WebSocket API

`velvet-brain` serves one HTTP API and one WebSocket on port `7420`. The TV apps and the phone remote use
these same routes, so a client you write can do everything they do.

This page explains authentication, viewer context, every endpoint and the `/ws/remote` protocol.
[`openapi.yaml`](openapi.yaml) is the machine-readable companion: an OpenAPI 3.1 document with every field,
type and status code, ready for a client generator. Shared types live in the MIT-licensed
[`velvet-proto`](../crates/velvet-proto/src/lib.rs); route-specific types live in
[`velvet-brain`](../crates/velvet-brain/src/http.rs) (AGPL-3.0-only).

**Jump to:** [Quick start](#quick-start) · [Conventions](#conventions) · [Authentication](#authentication) ·
[Viewer and room context](#viewer-and-room-context) · [Endpoints](#endpoints) · [WebSocket](#websocket-wsremote) ·
[Framed watch stream](#framed-watch-stream) · [Shared types](#shared-types)

## Quick start

On a Brain with default settings, no credential is needed from your own network:

```bash
BRAIN=http://velvet.local:7420

curl "$BRAIN/health"
curl "$BRAIN/api/v1/search?q=dune&kind=movie"
curl "$BRAIN/api/v1/profiles?device_id=living-room"   # who is watching on that TV
```

Start a title on a TV with a plan. It shows what will happen, runs exactly once and tells you whether the TV
confirmed:

```bash
curl "$BRAIN/api/v1/plans" -H 'Content-Type: application/json' \
  -d '{"intent":"play","to":"living-room","media":{"media_id":"movie:693134"}}'
# → {"plan_id":"…","intent":"play","effects":["Plays it on Living Room"], …}

curl -X POST "$BRAIN/api/v1/plans/<plan_id>/commit"
# → {"plan_id":"…","command_id":"…","state":"confirmed"}
```

## Conventions

- **Base URL.** `http://<brain>:7420`. Use the Brain's `.local` name, its LAN address or its Tailscale
  address. A request whose `Host` is anything else gets `403 untrusted host`, unless it matches the
  configured `lan_url` or `tailscale_url`.
- **JSON.** Request and response bodies are JSON in `snake_case`. Send `Content-Type: application/json`.
  Ignore fields and enum values you don't know. New ones can appear at any time. An absent field and `null`
  mean the same thing unless an endpoint says otherwise.
- **Paths.** Encode path segments. Artwork, subtitle and media paths in responses are relative to the Brain
  unless they start with `http`.
- **IDs.** A `media_id` is a string such as `movie:693134`, `series:1399` or `al:21`. `work_id` is Velvet's
  own numeric ID for a movie, series, season or special. Treat every other ID as opaque.
- **Times.** Timestamps are RFC 3339 in UTC unless a field says Unix seconds. Durations carry their unit in
  the name (`_secs`, `_ms`, `_mins`).
- **Browsers.** CORS allows origins on loopback, private LAN and Tailscale addresses, plus the Brain's own
  names. Two packaged TV apps are the only `file://` origins allowed, here and on `/ws/remote`:
  - LG webOS, by its exact origin `file://tv.getvelvet-webos`.
  - Samsung Tizen, which sends the bare origin `file://`. It counts only with exactly one `User-Agent` header, and
    that has to be a Samsung TV's: `Mozilla/5.0 (…)` with `SMART-TV` and `Tizen <version>` inside the parentheses.
    CORS replies therefore send `Vary: User-Agent` along with `Origin`. This can't tell two apps on one TV apart;
    `require_auth = true` and its per-TV bearer can.

  CORS only lets a page read the reply; it doesn't authorize the request. Both apps can read the public
  `GET /api/v1/setup/status`, but **First-run**, **Setup** and **Admin** endpoints refuse their origins with
  `403 untrusted origin`, whatever credential they send. Cross-origin pages can send `Authorization`, `Content-Type`,
  `X-Velvet-Device`, `X-Velvet-Profile`, `X-Velvet-Parental-Token` and `X-Velvet-Setup-Token`. Some routes
  [never send CORS headers](#routes-without-cors).
- **Body size.** The limit is 2 MiB unless an endpoint lists its own. A larger body gets `413`, usually in plain
  text. These routes answer a JSON `400` instead, as they do for any body they can't read:
  - Setup routes (`/api/v1/setup/…`)
  - `POST /api/v1/reception/settings`, which has a 4 KiB limit
  - `POST /api/v1/household/prefs`, `POST /api/v1/playback/prefs` and `POST /api/v1/wrestling/settings`
  - `POST /api/v1/devices/{device_id}/profile`

### Routes without CORS

These routes send no `Access-Control-Allow-Origin` to any origin:

- `/`, `/remote` and `/remote/…`
- `/api/v1/artwork/…` and `/api/v1/subtitles/file/…`
- [Watch Here media](#watch-here-media): playlists, segments, `/file` and `/subs`
- Local, media-server and addon media: `/api/v1/local/media/…`, `/api/v1/local/subs/…`,
  `/api/v1/adapters/media/…`, `/api/v1/adapters/subs/…` and `/api/v1/addons/media/…`
- LAN streams: `/api/v1/streams/lan/{token}/{filename}`

A page from another origin can still show them in a plain `<img>` or `<video>`. `fetch`, `hls.js`, `<track>` and
anything with a `crossorigin` attribute need a page served from the Brain's own origin, or a proxy of yours.

### Speculative requests

Send `X-Velvet-Prefetch: 1` when you warm up something the user might open next. The Brain gives these requests
the lowest priority. When it is busy, or the lookup fails, it answers `204` with no body instead of an error.
Title, series, work and stream-resolve requests support it.

### Errors

```json
{ "code": "ADDON_NOT_FOUND", "error": "no custom addon has this id", "hint": "See GET /api/v1/setup/addons for configured addons." }
```

`error` is a sentence for people and `hint` is optional. `code` is stable. When nothing more specific
applies, it follows the status:

| Status | Default `code` | Meaning |
| --- | --- | --- |
| `400`, `405`, `409`, `410`, `413`, `415`, `422` | `BAD_REQUEST` | The request can't be carried out as sent |
| `401` | `UNAUTHORIZED` | Missing or invalid credential |
| `403` | `FORBIDDEN` | Not allowed for this caller or viewer |
| `404` | `NOT_FOUND` | No such route or thing |
| `429` | `RATE_LIMITED` | Slow down. `Retry-After` is set when the wait is known |
| `502` | `UPSTREAM_ERROR` | A provider, addon or media server failed |
| `503` | `UNAVAILABLE` | The Brain is busy, offline or can't reach its storage |
| `500`, `501`, `504` | `INTERNAL_ERROR` | Anything else |

Some conflicts carry their reason in `error` and keep the default code. `409 profile_changed` is the
important one: `{"code":"BAD_REQUEST","error":"profile_changed"}`.

Three groups of routes answer differently:

- A body, path or query value that can't be parsed gets `400`, `413`, `415` or `422` with a **plain-text** message.
  The routes listed under [Body size](#conventions) answer a bad body with a JSON `400`.
- Watch Here routes (`/api/v1/watch` and `/api/v1/watch/{sid}…`) can answer `{"error": "…"}` without a `code`:
  for an unknown session, a failed or refused audio switch, a media error, or a concurrent start that failed. Go
  by the status when `code` is missing.
- Media routes that carry their credential in the URL answer with a status and no body.

Any route can also return `500` or `503`. The endpoint entries list only the statuses with something specific
to say.

### Caching

- Replies about a selected viewer, and every reply from `/api/v1/profiles` and `/api/v1/radar`, are
  `Cache-Control: private, no-store`. So are `library:*` and `addoncat:*` feeds, library facets, and any
  discovery catalog that reflects a library or an addon.
- Plans, Watch Here, household and playback preferences, Saved, wrestling, and local, media-server and addon
  routes also add `Referrer-Policy: no-referrer` and `X-Content-Type-Options: nosniff`. This covers their
  errors too, because even a refusal says something about the household.
- Setup, admin and pairing routes are never stored.
- Artwork is content-addressed and cacheable for a year.

## Authentication

Every endpoint below names one of these tiers. `openapi.yaml` carries the same label as `x-velvet-auth`.

| Tier | Who gets in |
| --- | --- |
| **Public** | Anyone who can reach the Brain. |
| **Household** | Anyone on an open Brain. With `require_auth = true`, an enrolled phone or TV. |
| **Bearer** | An enrolled phone or TV, always. |
| **First-run** | Same as Setup. Until setup first completes on an open Brain, also a direct [local request](#first-run-access). |
| **Setup** | Admin token, setup token, or an enrolled phone on a `require_auth` Brain. A phone also needs an [unlock token](#pins) while a household PIN is set. |
| **Admin** | Admin token, or an enrolled phone on a `require_auth` Brain. |
| **Watch capability** | The capability of one Watch Here session: `c=` in the URL or the `velvet_watch` cookie. |
| **Media ticket** | A signed `t=` ticket that is already part of the URL. |
| **URL capability** | The unguessable URL itself. |

### Open LAN and `require_auth`

By default a Brain trusts its LAN and household routes need no credential. Don't send a stale one: a request
with an `Authorization` header that doesn't check out gets `401` even on an open Brain.

With `brain.require_auth = true`, household routes need a bearer token:

```http
Authorization: Bearer <token>
```

Get one from `POST /api/v1/pairing/exchange`. The role decides what it can do:

- **`remote`** (phones and general clients). Exchange the 6-digit code or a pairing link token. It covers
  household, setup and admin routes. Phones can enroll only while `require_auth` is on.
- **`tv`** (one device). Exchange the 8-digit TV code from the Brain host together with a `device_id`. The
  token acts only for that `device_id`: naming another TV is a `403`, and setup routes are closed to it. TVs
  can enroll on an open Brain too, which reserves their ID.

Tokens don't expire. The Brain stores only a hash, so keep the token you were given. The profile routes also
accept an admin or setup token in place of a bearer.

### Setup and admin credentials

| Header | Where it comes from |
| --- | --- |
| `X-Velvet-Admin-Token` | `admin.token` in the Brain's data directory. It changes every time the Brain starts. |
| `X-Velvet-Setup-Token` | `POST /api/v1/setup/token` or `velvet-brain setup-url`. Lasts 15 minutes. |

Outside [first-run access](#first-run-access), being on the same machine isn't a credential. A browser's `Origin`
must match the Brain. Without an accepted credential, setup routes answer `401 SETUP_TOKEN_REQUIRED`.

### First-run access

A new Brain accepts provider credentials without a token, so that someone on the LAN can set it up. This covers
only the endpoints marked **First-run**, and only while all of these are true:

- `require_auth` is off.
- Setup has never completed, and `needs_setup` is still `true`.
- The connection comes from the same machine or from a private or link-local LAN address. Tailscale addresses
  don't count.
- `Host` is `localhost`, or a loopback or private IP address such as `192.168.1.20:7420`. The Brain's `.local` name
  doesn't qualify, so use its address.
- The request wasn't forwarded: it has no `Forwarded`, `X-Forwarded-*`, `X-Real-IP` or `Tailscale-User-Login`
  header.

A household PIN set this early still has to be [unlocked](#pins) first.

`GET /api/v1/setup/status` applies the same rules and reports `setup_token_required: false` when they all hold, or
when only the household PIN is missing. That doesn't cover the request's `Origin`, which can still be refused. Check
`setup_unlocked` instead: it is `true` only when the `Origin` is accepted and the PIN is unlocked too.

### PINs

A household PIN locks setup routes and profile changes. A locked request gets `403 PIN_REQUIRED` with
`pin_target` and `pin_length`. Either send the PIN in the request's own `pin` field, where it has one, or
trade it for a 15-minute token at `POST /api/v1/profiles/unlock` and send that as `X-Velvet-Parental-Token`.
An admin or setup token skips the household PIN on setup routes and profile edits, but not when switching viewers.

On setup and admin routes the PIN is an extra lock, never a credential:

- **No credential.** The answer is `401` whether or not a PIN is set, and an unlock token doesn't change that.
- **Enrolled phone on a `require_auth` Brain, or [first-run access](#first-run-access).** `403 PIN_REQUIRED` until
  the request also carries an unlock token.
- **Admin or setup token.** Works without the PIN, on the routes that accept that token.

`GET /api/v1/diagnostics`, `GET /api/v1/devices` and `GET /api/v1/streams/lan/telemetry` need a setup credential but
not the PIN. Reloading plugins or libraries through `/api/v1/admin/reload` always takes the admin token. A TV on a
restricted profile is refused with or without an unlock token.

While no household PIN is set, nobody can prove one, so setting the first takes a setup credential or first-run
access. See [`POST /api/v1/profiles/pin`](#post-apiv1profilespin).

### Media URLs

A video player can't attach headers, so media URLs carry their own credential. Treat the whole URL as a
secret, and never log it or show it.

- **Watch Here.** `WatchSession` URLs include `c=<capability>`. A same-origin page can call
  `POST /api/v1/watch/{sid}/lease` once and use the `velvet_watch` cookie instead: it is `HttpOnly`,
  `SameSite=Strict` and limited to that session's path. A hand-off ticket also travels in `c=` but opens only
  `/file`. An unknown session and a wrong capability both answer `404`.
- **Local files, media servers and addons.** `t=<ticket>` is signed for one file and one version of it.
- **LAN streams.** The token is in the path and works only for direct LAN peers.

## Viewer and room context

A household shares one Brain, and each TV has a current viewer. History, recommendations and restrictions
follow that viewer. The Brain decides who it is. Your client says which room it means and who it expects to
find there:

| Header | Value |
| --- | --- |
| `X-Velvet-Device` | Device ID of the TV the request is about. |
| `X-Velvet-Profile` | ID of the viewer you believe is active there. Without a TV, the viewer this browser is using. |
| `X-Velvet-Viewer-Token` | Without a TV, the `viewer_token` you got for a profile that has its own PIN. |

A TV with its own bearer is always its own room and can leave the first header out.

Viewer IDs are `household` (Everyone), `guest` (Guest night, which saves nothing), `profile:<uuid>` for saved
profiles and `viewer:<name>` for temporary viewers. Use them exactly as returned.

**Without a TV** a browser has its own viewer. Choose one with
[`POST /api/v1/profiles/select`](#post-apiv1profilesselect) and no `device_id`, keep the ID yourself, and send it as
`X-Velvet-Profile` with no `X-Velvet-Device`. With neither header a request acts as Everyone. An unknown or deleted
profile, or a temporary `viewer:` name, answers `409 profile_changed`. A profile with its own PIN also needs the
`viewer_token` from the select reply. Without a valid one the answer is `403 VIEWER_TOKEN_REQUIRED` with `pin_target`
and `pin_length`: select the profile again with its PIN. That differs from `PIN_REQUIRED`, which the request itself can
answer with a PIN or an unlock token. The token lasts 12 hours and ends early when that PIN changes, the profile is
deleted or the Brain restarts, so read `GET /api/v1/profiles` again after reconnecting. It only identifies the viewer:
it opens no settings and can't change the PIN. Keep it out of permanent storage.

**What this protects.** A profile's own PIN is enforced by the Brain: no browser can choose or name that profile
without it. Once someone switches a TV to it, requests about that TV act as it until the TV's viewer changes. A Kids
or otherwise restricted profile is not a lock on a browser. The Brain holds a TV's viewer, but without a TV it only
knows the one the request names. So the Guardian PIN is asked for when a browser says it is leaving a restricted
profile. On an open network, another browser, a private window or a request without `X-Velvet-Profile` simply starts
as Everyone. To keep someone out of a profile, give that profile a PIN.

**If the viewer changed** since you last looked, the Brain refuses the request instead of applying it to the
wrong person:

```http
HTTP/1.1 409 Conflict

{"code":"BAD_REQUEST","error":"profile_changed"}
```

Fetch `GET /api/v1/profiles?device_id=…`, show the new viewer and let the user decide again. That request
ignores a stale `X-Velvet-Profile`, so it always gets you unstuck. Its `room_rev` and `active_id` describe the
same moment. On one WebSocket connection, ignore a lower `room_rev` than you've already seen. Revisions start
over when the Brain restarts.

**Non-ASCII IDs.** Headers carry ASCII only. For a `viewer:` ID with other characters, send `utf8:` followed by
the percent-encoded UTF-8 ID. `viewer:zoë` becomes:

```http
X-Velvet-Profile: utf8:viewer%3Azo%C3%AB
```

Use this form only when it is needed, and only in this header. An ASCII ID in `utf8:` form is refused with `400`.

**Playback reports keep their original viewer.** Progress, outcome, release, track and Watch Here session
requests belong to the play they name. They still work after the room switches to someone else, so keep sending
the viewer the play started with.

**Guest night.** Marking watched, saving, history changes, radar and preference changes answer `403`.

**Restricted profiles.** Titles outside the viewer's limits are left out of lists. Asking for one directly gets
`403 CONTENT_BLOCKED`.

### Other guards against stale actions

| Guard | Protects |
| --- | --- |
| `playback_id` and rising `event_seq` on progress | A screen that lost the playhead can't write over the one that has it. |
| `expected_playback_id` on play | A recovering TV can't take the playhead back from another screen. |
| `strict_expected_playback_id` and rising `switch_seq` on play | A late source switch can't undo a newer one. |
| `idempotency_key` on plans and Watch Here | A retry returns the first result instead of acting twice. |
| `expected` revision on pins, `revision` on radar | An edit applies only to the version you saw. |

## Endpoints

Request bodies use TypeScript notation: `?` marks an optional field. Names such as `MediaItem` are schemas in
[`openapi.yaml`](openapi.yaml), and the most used ones are listed under [Shared types](#shared-types).
Any endpoint can answer `403` for an untrusted host. Household entries also leave out `401`, `400` for malformed
viewer headers and `409 profile_changed`, which any of them can return.

| Group | Covers |
| --- | --- |
| [Service](#service) | Liveness, the endpoint index, update status and diagnostics. |
| [Pairing and identity](#pairing-and-identity) | Enroll a phone or TV, verify the Brain's key and open a WebSocket. |
| [Browse and discovery](#browse-and-discovery) | Home rails, feeds, genre catalogs and lenses. |
| [Search and links](#search-and-links) | Find titles, people and studios, or resolve a pasted link. |
| [Titles](#titles) | Movies, series, anime works, episodes, connections, reception and artwork. |
| [Streams and playback](#streams-and-playback) | Resolve sources, start a play and report how it went. |
| [Subtitles](#subtitles) | Search online subtitles and follow automatic retiming. |
| [History, Saved and Radar](#history-saved-and-radar) | Progress, watched marks, the Saved list and Release Radar. |
| [Profiles and preferences](#profiles-and-preferences) | Viewers, PINs, tonight's audience and shared settings. |
| [Devices](#devices) | Register a TV's hardware and manage known TVs. |
| [Plans](#plans) | Preview an action on a TV, then commit it exactly once. |
| [Watch Here control](#watch-here-control) | Play on this phone or computer. The caller must own the session. |
| [Watch Here media](#watch-here-media) | Playlists, segments, files and subtitles of a session. Use the URLs from `WatchSession` as they are. `v=` in them is the media revision, and an old one answers `404`. |
| [Print pins](#print-pins) | Keep one release across a season. See [Print pins](PINS-AND-TIMELINE.md). |
| [Libraries and relayed media](#libraries-and-relayed-media) | Local folders, media servers and addon streams. |
| [Setup and administration](#setup-and-administration) | Credentials, addons, media servers, local libraries and plugins. |
| [Web remote and WebSocket](#web-remote-and-websocket) | The bundled phone app and the live event socket. |

## Service

Liveness, the endpoint index, update status and diagnostics.

### `GET /health`

**Liveness, version and loaded plugins.** `check_wan=1` refreshes the internet reachability probe before
answering. Concurrent callers share one probe.

- **Auth:** Public.
- **Query:** `check_wan` (number): `1` refreshes `wan` first.
- **Returns:** `200` `Health`.

  ```ts
  {
    status: "ok", version: string, uptime_secs: number, brain_name: string, brain_id: string,
    plugins: LoadedPluginInfo[], plugin_count: number, custom_addon_count: number, ranker: string,
    wan: "unknown" | "online" | "offline"
  }
  ```

### `GET /api/v1`

**Endpoint index and capability flags.** A curated subset of the routes with one-line descriptions. Use
`capabilities` for feature detection and [`openapi.yaml`](openapi.yaml) for the complete route list.

- **Auth:** Public.
- **Returns:** `200` `ApiIndex`.

  ```ts
  {
    version: string, api_version: "v1", capabilities: string[],
    routes: { method: string, path: string, description: string }[]
  }
  ```

### `GET /api/v1/system/update`

**Cached release update status.** Reads the cached result. It never triggers an outbound check, and it takes
no query parameters.

- **Auth:** Household.
- **Returns:** `200` `UpdateStatus`.

  ```ts
  {
    current_version: string, latest_version?: string, update_available: boolean, status: UpdateCheckState,
    release_url?: string, checked_at?: string, enabled: boolean, install_kind: string
  }
  ```

- **Errors:** `400` any query string was sent.

### `GET /api/v1/system/status`

**Cached service health.** Household access, including enrolled TVs. No query parameters, no outbound
requests and no HTTP caching. Returns `200` with `summary` (unknown, healthy, attention, degraded or offline),
`internet` (unknown, online or offline) and `providers`, ordered by severity. Each row has a public
`provider` identifier or generic alias, `kind`, `runtime_health` and optional `subscription`. Unknown
means there is no recent observation. HTTP errors follow the update endpoint above.

Runtime health includes `state`, optional `observed_at` and `retry_after_secs`. Subscription data includes
`state` (active, free, expired or unknown), UTC `checked_at`, `stale` and optional `plan`, `expires_at`,
`days_remaining`, `auto_renews`, `quota_used_pct` and `quota_reset_at`. A locked household omits
subscriptions. Restricted viewers also omit external source services. Diagnostics provider slots expose
the same optional health and subscription fields separately from credential validation.

### `GET /api/v1/diagnostics`

**Runtime report: slots, plugins, devices, recent resolves.** `probe=1` makes live provider and addon checks.
Probes are skipped while a household PIN is set and the caller hasn't unlocked it.

- **Auth:** Setup.
- **Query:** `probe` (number): `1` runs live provider checks. Default `0`.
- **Returns:** `200` `DiagnosticsReport`.
- **Errors:** `400` `probe` is not `0` or `1`.

## Pairing and identity

Enroll a phone or TV, verify the Brain's key and open a WebSocket.

### `GET /api/v1/pairing`

**LAN, Tailscale and mDNS URLs plus the pair code.** With `require_auth = true`, `pair_code` is an empty
string unless the caller holds an admin token or an enrolled `remote` bearer.

- **Auth:** Public.
- **Returns:** `200` `PairingInfo`.

  ```ts
  {
    brain_name: string, lan_url: string, tailscale_url: string | null, tailscale_name_url?: string,
    pair_code: string, remote_url: string, mdns_url?: string
  }
  ```

### `GET /api/v1/pairing/qr.svg`

**Web remote link as an SVG QR code.** The pair code is embedded as `#pair=` only for callers who could also
read it from `GET /api/v1/pairing` on a `require_auth` Brain.

- **Auth:** Public.
- **Query:** `target` (`mdns` \| `lan` \| `tailscale`): Which address to encode. Default `mdns`, falling back
  to `lan`.
- **Returns:** `200` `image/svg+xml`.
- **Errors:**
  - `400` Unknown `target`.
  - `404` No Tailscale address.

### `POST /api/v1/pairing/exchange`

**Trade a pair code or link token for a bearer token.** Send `token` (from a pairing link) or `code`. If both are
there, `token` wins. A TV sends the 8-digit TV code from the Brain host and its `device_id`: 1 to 128 ASCII
letters, digits, `.`, `_` or `-`. A phone must not send `device_id`. Attempts are rate limited.

- **Auth:** Public.
- **Body:** `PairingExchangeRequest`

  ```ts
  { code: string } | { token: string }
  // and
  { device_name?: string | null, role?: "remote" } | { device_name?: string | null, role: "tv", device_id: string }
  ```

- **Returns:** `200` `PairingToken`. Enrolled. Store the token; it is not shown again.

  ```ts
  { token: string, token_type: "Bearer" }
  ```

- **Errors:**
  - `400` No credential, or `device_id` missing, malformed or sent for a phone.
  - `403` Invalid or expired code.
  - `409` `AUTH_NOT_REQUIRED` for a phone on an open Brain, or the TV ID is already enrolled.
  - `429` `RATE_LIMITED`: too many attempts.

### `POST /api/v1/pairing/link`

**Mint a single-use pairing link (5 minutes).**

- **Auth:** Admin.
- **Returns:** `200` `PairingLinkResponse`.

  ```ts
  {
    brain_name: string, pair_url: string, expires_in_secs: number, single_use: boolean,
    mdns_pair_url?: string, tailscale_pair_url?: string
  }
  ```

- **Errors:** `409` `AUTH_NOT_REQUIRED`: the Brain is open.

### `POST /api/v1/identity/challenge`

**Sign a nonce with the Brain's P-256 key.** The ECDSA P-256/SHA-256 (ASN.1 DER) signature covers
`"velvet-brain-identity-v1\0" || nonce || require_auth` where `require_auth` is one byte, `0` or `1`. Pin
`public_key` on first contact.

- **Auth:** Public.
- **Body:** `IdentityChallengeRequest`

  ```ts
  { nonce: string }
  ```

- **Returns:** `200` `IdentityProof`.

  ```ts
  { public_key: string, signature: string, require_auth: boolean }
  ```

- **Errors:** `400` `nonce` is not 32 hex-encoded bytes.

### `POST /api/v1/ws/ticket`

**Trade a bearer for a single-use WebSocket ticket.** Needs an enrolled `remote` or `tv` bearer, even on an
open Brain. The ticket lasts 30 seconds, works once and must be redeemed from the same `Origin` it was minted
from. See [WebSocket](#websocket-wsremote).

- **Auth:** Bearer.
- **Returns:** `200` `WsTicket`.

  ```ts
  { ticket: string, expires_in: number }
  ```

- **Errors:**
  - `400` Malformed or repeated `Origin`.
  - `401` No enrolled bearer.
  - `503` Too many tickets pending.

## Browse and discovery

Home rails, feeds, genre catalogs and lenses.

### `GET /api/v1/home`

**Home rails for the current viewer and TV.**

- **Auth:** Household.
- **Returns:** `200` `HomeSnapshot`.

  ```ts
  { generated_at: string, brain_name: string, rails: HomeRail[] }
  ```

- **Errors:** `500` the catalog could not be read.

### `GET /api/v1/discovery`

**Browse catalog, or one lens page.** With no query string this returns the browse catalog, whose `id` values
are feeds for `GET /api/v1/feed/{feed}`. With any lens parameter it runs a lens and returns a `DiscoveryPage`.
Lists are comma separated and unknown parameters are refused.

When the viewer may use at least one local library or enabled media server, the catalog also carries `library`,
starts with whichever of the `library:movies`, `library:tv` and `library:anime` categories apply, and is sent with
`Cache-Control: private, no-store`. Otherwise `library` is absent.

Enabled catalogs of custom Stremio addons follow as `addoncat:*` categories in the `list` group, for viewers allowed
external sources only. With any addon configured the catalog is also `private, no-store`. `addon_catalogs_warming`
means an addon has not answered yet, so its categories may be missing: ask again in a few seconds.

- **Auth:** Household.
- **Query:** the `LensParams` fields, listed under [`POST /api/v1/discovery`](#post-apiv1discovery).
- **Returns:** `200` `DiscoveryCatalog` or `DiscoveryPage`. `DiscoveryCatalog` without a query string, else
  `DiscoveryPage`.

  ```ts
  // DiscoveryCatalog
  { categories: DiscoveryCategory[], library?: LibraryDiscoverySummary, addon_catalogs_warming?: boolean }
  // LibraryDiscoverySummary
  {
    enabled: boolean, library_only?: boolean, sections?: ("movies" | "tv" | "anime")[],
    custom_tabs?: { id: string, label: string, feed: string }[], has_collections?: boolean,
    shelves?: { id: string, label: string, feed: string }[]
  }
  ```

  `library_only` is `true` when the viewer can use no external streaming source, and absent otherwise. `sections`
  lists the kinds the library holds now, and is absent while it is empty.

  `custom_tabs` are the libraries the household gave a tab of their own (`own_tab` on a local library,
  `tab_libraries` on a media server), local ones first. `feed` is `library:custom:<id>`. What is in such a library is in
  its tab only: never in `library:all`, `library:movies`, `library:tv` or `library:anime`. A film that is also in an
  ordinary library stays in Movies with that copy. `has_collections` is `true` when `library:collections` has something
  for this viewer. Both are absent when there is nothing to show, and so is a tab with nothing this viewer may see.

  `shelves` are the household's [smart playlists](for-users/LOCAL-LIBRARIES.md#smart-playlists), in the order of their
  file names. `feed` is `library:shelf:<id>`. They are views: their titles stay in every other section. Show them with
  the collections, not as tabs. A shelf with nothing this viewer may see is left out, and the list is absent when it is
  empty. Files that come, go or change count on the next request.

- **Errors:**
  - `400` `INVALID_LENS`: unknown or malformed parameter, or a stale cursor.
  - `503` `UNAVAILABLE`: the lens query failed.

### `POST /api/v1/discovery`

**Run a lens from a JSON body.** Same parameters as the `GET` form, with JSON arrays for lists. Page by
sending `next_cursor` back as `cursor`.

- **Auth:** Household.
- **Body:** `LensParams`

  ```ts
  {
    preset?: string, domain?: string[], formats?: string[], tags_all?: string[], tags_any?: string[],
    tags_none?: string[], min_tag_rank?: number, exclude_spoilers?: boolean, studio_id?: string,
    person_id?: string, season?: string, season_year?: number, airing_status?: string, min_year?: number,
    max_year?: number, max_runtime_mins?: number, max_episodes?: number, sort?: string, limit?: number,
    cursor?: string
  }
  ```

- **Returns:** `200` `DiscoveryPage`.

  ```ts
  {
    items: LensItem[], has_more: boolean, next_cursor?: string, total_estimate?: number, partial: boolean,
    applied_lens: AppliedLens
  }
  ```

- **Errors:**
  - `400` `INVALID_LENS`.
  - `415` `UNSUPPORTED_MEDIA_TYPE`: not JSON.
  - `503` `UNAVAILABLE`.

### `GET /api/v1/discovery/lenses`

**Lens presets resolved against today's date.**

- **Auth:** Household.
- **Returns:** `200` `LensPresetsResponse`.

  ```ts
  { presets: LensPresetDescriptor[] }
  ```

### `GET /api/v1/anime/discovery`

**Anime seasons, genres, studios and lists.** Starts with a `library:anime` category when the viewer's own library
covers anime, and ends with the anime `addoncat:*` categories of `GET /api/v1/discovery`, unless the catalog is
empty. While any local library, media server or custom addon is enabled, a catalog with categories is
`Cache-Control: private, no-store`.

- **Auth:** Household.
- **Returns:** `200` `AnimeDiscoveryCatalog`.

  ```ts
  { categories: DiscoveryCategory[] }
  ```

### `GET /api/v1/feed/{feed}`

**One page of a feed.** `feed` is a category `id` from a discovery catalog, or a live personal/library feed
(`history_*`, `saved_*`, `radar_*`, or `library:<section>` / `library:<section>:{recent,az}`, where `<section>` is
`all`, `movies`, `tv`, `anime`, `collections`, `custom:<id>` or `shelf:<id>`).
`device` lets a phone ask for a TV's `print_ready` badges; a TV bearer always means its own TV.

`library:*` feeds list the viewer's own local and media-server titles, most recently added first unless `:az` or
`sort` says otherwise. They are read live on every request and sent with `Cache-Control: private, no-store`. A page has
30 titles, or `page_size` of them (1 to 100). Other feeds ignore `page_size`.

`library:custom:<id>` is a library with a tab of its own, as `custom_tabs` of `GET /api/v1/discovery` lists them. An
unknown ID gives an empty page. `library:collections` holds the folders of `videos` libraries and of Jellyfin and Plex
home video libraries without a tab. A folder of two or more unnumbered files in a `series` or `anime` library is one card
in `library:tv` or `library:anime` instead. An item that a server has in Movies and in a home video library is in both.

`library:shelf:<id>` is a smart playlist, as `shelves` of `GET /api/v1/discovery` lists them. It picks from every film
and show in the viewer's libraries, those with a tab of their own included, but never from home videos, folders or
extras. What the viewer may not see is gone before the playlist's rules and limit apply. Without `:recent`, `:az` or
`sort` it is in the playlist's own order, and those put the same titles in another one: the limit always cuts the
playlist's own order. A random order is the same for a viewer until midnight UTC, so its pages fit together.
`total_results` says how many titles all pages have, after the limit and the filters below; no other feed has it. An
unknown ID gives an empty page titled `Library`, and so does a shelf with nothing this viewer may see.

A folder is one card with a `collection:…` ID, its name as `title` and its number of videos in `overview`. It is not a
playable title. Open it with
[`GET /api/v1/library/collection/{id}`](#get-apiv1librarycollectionid). A video that is in no folder is a card of its
own (`local:…` or `adapter:…`) and plays like any title.

`watch`, `genre`, `tag` and `source` narrow a `library:*` feed. A title has to match all that are given, and pages
count only titles that do. A blank value is no filter. `genre` and `tag` match a whole value in any case, `source` an
exact ID; [`GET /api/v1/library/facets`](#get-apiv1libraryfacets) lists the values in use. A value nothing has gives an
empty page, and a title the viewer may not see is never in one.

`watch` goes by the viewer's own progress, in units: a film is one, and a show has one for each episode in the library,
specials included. Episodes watched elsewhere that the library lacks don't count.

| `watch` | Films | Shows |
| --- | --- | --- |
| `unwatched` | Not finished. A paused film is still unwatched. | At least one episode in the library isn't watched. |
| `in_progress` | Has a resume point, as in Continue Watching. | An episode is watched or has a resume point, but not all are watched. |

So every title in progress is also unwatched, and one watched to the end is neither. For Guest everything is unwatched
and nothing is in progress.

A title's `genre` values come from the catalog, its media server and its `.nfo` files together. Where the `.nfo` has
precedence (`prefer_nfo`, or `<lockdata>true</lockdata>`) and names any genre, only its own count. `tag` values are the
`<tag>`s of its `.nfo` files. They never come from a catalog, and no catalog refresh changes them.

`addoncat:<addon_id>:<type>:<catalog>` feeds are catalogs of custom Stremio addons. Treat the ID as opaque: it is at
most 96 bytes, and `<catalog>` is a digest when the addon's own catalog ID would not fit. They are `private, no-store`
too. While an addon or its manifest is unreachable, its last good page is served, or an empty one if there is none; a
catalog the addon says is empty is shown as empty. A page past its lifetime is served once more while it refreshes.
Artwork is always a Brain path, never the addon's own URL. Any `addoncat:*` feed is empty for a viewer who is not
allowed external sources. Titles an addon lists by IMDb ID get `series:<tmdb>` and `movie:<tmdb>` IDs once the Brain
knows them, and are `series:tt…` and `movie:tt…` until then.

- **Auth:** Household.
- **Query:**
  - `page` (number): 1-based page. Default `1`.
  - `page_size` (number): titles per page of a `library:*` feed, `1` to `100`. Default `30`.
  - `device` (string): TV to evaluate for.
  - `sort` (string): `recent` or `az`. Overrides the order in a `library:*` feed ID. Other feeds ignore it.
  - `watch` (string): `all`, `unwatched` or `in_progress`. Default `all`. `library:*` feeds only, like the three below.
  - `genre` (string): a genre.
  - `tag` (string): an `.nfo` tag.
  - `source` (string): `local:<library_id>` or `adapter:<adapter_id>`.
- **Returns:** `200` `FeedPageResponse`.
- **Errors:**
  - `400` Unknown studio or network shelf, an unknown `library:*` feed, `sort` or `watch`, or an `addoncat:*` feed whose
    addon is not configured, no longer lists that catalog, or has it switched off.
  - `404` Unknown wrestling feed, or the wrestling section is off.
  - `502` `UPSTREAM_ERROR`: the catalog provider failed.

### `GET /api/v1/library/facets`

**What a Library section can be filtered by.** The distinct genres, `.nfo` tags and sources of the titles this viewer
may see in the section, read live and sent with `Cache-Control: private, no-store`. Values are sorted, and spelled as
first found. An empty list means that filter has no use: hide it. All are empty for a viewer without a library.

- **Auth:** Household.
- **Query:** `section` (string): `all`, `movies`, `tv`, `anime`, `collections`, `custom:<id>` or `shelf:<id>`. Default
  `all`.
- **Returns:** `200` `LibraryFacetsResponse`.

  ```ts
  {
    section: string, // as asked for
    genres: string[],
    tags: string[],
    sources: { id: string, label: string }[] // id as `source` takes it
  }
  ```

- **Errors:** `400` Unknown `section`.

### `GET /api/v1/library/collection/{id}`

**The videos in a folder card.** `id` is the `collection:…` ID of a card in a `library:*` feed, percent-encoded. Treat it
as opaque. It stays the same until the folder is renamed. Videos in subfolders are included. Only videos this viewer may
see are listed and counted. Read live and sent with `Cache-Control: private, no-store`.

- **Auth:** Household.
- **Query:** `sort` (string): `az`, by filename with numbers in counting order, or `recent`. Default `az`.
- **Returns:** `200` `CollectionDetail`.

  ```ts
  {
    id: string, title: string, poster_path?: string, backdrop_path?: string, count: number,
    items: {
      media_id: string, title: string, filename: string, duration_secs?: number, added_at: string,
      still_path?: string, progress?: WatchProgress
    }[]
  }
  ```

  Resolve, play and mark a video watched under its `media_id` with `kind: "movie"`.

- **Errors:**
  - `400` Unknown `sort`.
  - `404` No such folder, or nothing in it that this viewer may see. The two look the same on purpose.

### `GET /api/v1/wrestling/settings`

**Is the opt-in wrestling section on?**

- **Auth:** Household.
- **Returns:** `200` `WrestlingPrefs`.

  ```ts
  { enabled: boolean, rev: number }
  ```

### `POST /api/v1/wrestling/settings`

**Turn the wrestling section on or off.** Broadcasts `wrestling_prefs`.

- **Auth:** Household.
- **Body:** `WrestlingPatch`

  ```ts
  { enabled: boolean }
  ```

- **Returns:** `200` `WrestlingPrefs`.

  ```ts
  { enabled: boolean, rev: number }
  ```

- **Errors:** `400` malformed body.

### `GET /api/v1/wrestling/discovery`

**Wrestling feed catalog.**

- **Auth:** Household.
- **Returns:** `200` `DiscoveryCatalog`.

  ```ts
  { categories: DiscoveryCategory[] }
  ```

- **Errors:** `404` the section is off.

### `GET /api/v1/wrestling/feed/{feed}`

**One page of a wrestling feed.**

- **Auth:** Household.
- **Query:** `page` (number): 1-based page. Default `1`.
- **Returns:** `200` `FeedPageResponse`.
- **Errors:** `404` the section is off, or the feed is unknown.

## Search and links

Find titles, people and studios, or resolve a pasted link.

### `GET /api/v1/search`

**Search the catalog, libraries and media servers.**

- **Auth:** Household.
- **Query:**
  - `q` (string, required): Search text.
  - `kind` (string): `movie`, `series` or `anime`. Unknown values are ignored.
- **Returns:** `200` `MediaItem[]`.
- **Errors:**
  - `400` `q` is missing.
  - `503` Local inventory unavailable.

### `GET /api/v1/recall`

**Instant local recall: titles plus people, studios and collections.** Answers from the local graph only. Show
it first, then merge `GET /api/v1/search`.

- **Auth:** Household.
- **Query:**
  - `q` (string, required): Search text, up to 256 bytes.
  - `device` (string): TV to evaluate for.
- **Returns:** `200` `RecallResponse`.

  ```ts
  { query: string, works: MediaItem[], entities: EntityHop[], elapsed_us: number }
  ```

- **Errors:** `400` `q` is too long.

### `GET /api/v1/connections/{kind}/{id}`

**Everything by one person, studio or collection.** `kind` is `person`, `studio`, `collection`, or `work` with
`role=similar_to` for "More like this". `id` comes from a `WorkConnection` or `EntityHop`, for example
`tmdb:person:137427`.

- **Auth:** Household.
- **Query:**
  - `role` (ConnectionRole): Credit to filter by.
  - `local` (number): `1` answers from the local graph without asking a provider.
  - `device` (string): TV to evaluate for.
- **Returns:** `200` `ConnectionWall`.

  ```ts
  {
    role: ConnectionRole, kind: "work" | "person" | "studio" | "collection", id: string, name: string,
    role_caption: string, items: MediaItem[], total: number, watched: number, summary: string,
    enriched: boolean
  }
  ```

- **Errors:**
  - `400` Unknown `kind` or `role`, or an `id` that doesn't match them.
  - `404` Nothing known for this node.

### `POST /api/v1/throw/resolve`

**Turn a pasted link into a title.** Accepts IMDb, TMDb, AniList, MyAnimeList and Letterboxd links or a bare
`tt…` id. The Brain never fetches the pasted URL. An unrecognized link is a `200` with `recognized: false`.
Body limit 16 KiB.

- **Auth:** Household.
- **Body:** `ThrowResolveRequest`

  ```ts
  { input: string, device_id?: string | null }
  ```

- **Returns:** `200` `ThrowResolveResponse`.

  ```ts
  {
    recognized: boolean, source?: "imdb" | "tmdb" | "anilist" | "mal" | "letterboxd",
    primary?: ThrowMediaSummary, season?: number, episode?: number, candidates?: ThrowMediaSummary[],
    note?: string
  }
  ```

- **Errors:**
  - `400` Malformed body.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `413` `INPUT_TOO_LONG`, or a body over the limit.
  - `429` `RATE_LIMITED`: too many links at once.

## Titles

Movies, series, anime works, episodes, connections, reception and artwork.

### `GET /api/v1/media/{id}`

**Title detail.** `id` is a media ID such as `movie:603`, `series:1399`, `anime:…`, `al:…`, `work:…`,
`local:…` or `adapter:…`. Accepts [speculative requests](#speculative-requests).

`extras` are the bonus videos in the `Extras`, `Featurettes`, `Deleted Scenes`, `Behind The Scenes`, `Interviews`,
`Scenes`, `Shorts` and `Trailers` folders next to the title's local files. Series and work detail carry them too. They are
never cards of their own, and not in Continue Watching or history. An extra has the rating of its title, and is left out
when this viewer may not use its library. One whose title is gone or can't be told is not listed and can't be played.
The field is absent when there are none. Extras of a Jellyfin or Plex title are not listed.

Shows and anime works carry `owned` and `ended`, decided as on series and work detail. `owned` counts only
libraries this viewer may use. `ended` is absent when nothing says so.

- **Auth:** Household.
- **Returns:** `200` `MediaDetailResponse`: the `MediaItem` itself with `extras` added. Title; `204` speculative request declined (`X-Velvet-Prefetch: 1` only).

  ```ts
  MediaItem & { extras?: ExtraItem[] }
  // ExtraItem
  {
    id: string, title: string,
    kind: "featurette" | "deleted_scene" | "behind_the_scenes" | "interview" | "scene" | "short" | "trailer" | "extra",
    duration_secs?: number, still_path?: string, progress?: WatchProgress
  }
  ```

  Resolve, play and mark an extra watched under its `id` (`local:<file_id>`) with `kind: "movie"`. `extra:<file_id>` is
  accepted for the same file here, in `POST /api/v1/streams/resolve` and in `POST /api/v1/streams/play`.

- **Errors:**
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` Unknown title.
  - `503` Local inventory unavailable.

### `GET /api/v1/media/{id}/connections`

**People, studio and collection chips for a title.**

- **Auth:** Household.
- **Returns:** `200` `WorkConnection[]`.
- **Errors:**
  - `400` Empty or oversized `id`.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.

### `GET /api/v1/media/{id}/reception`

**Critic and audience scores plus optional reviews.** Provider failures are reported in `scores_error` and
`reviews_error`, not as an HTTP error. See [Title Reception](RECEPTION.md).

- **Auth:** Household.
- **Query:** `refresh` (string): `1`, `true` or `yes` asks the providers again.
- **Returns:** `200` `MediaReceptionResponse`.

  ```ts
  {
    media_id: string, scores_configured: boolean, reviews_enabled: boolean, scores?: ReceptionScoresBlock,
    reviews?: ReceptionReviewsBlock, scores_error?: string, reviews_error?: string
  }
  ```

- **Errors:**
  - `400` Empty or oversized `id`.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.

### `GET /api/v1/reception/settings`

**Are community reviews on?**

- **Auth:** Household.
- **Returns:** `200` `ReceptionPrefs`.

  ```ts
  { reviews_enabled: boolean, rev: number }
  ```

- **Errors:** `503` setting unavailable.

### `POST /api/v1/reception/settings`

**Turn community reviews on or off.** Broadcasts `reception_prefs`. Body limit 4 KiB; a larger body gets `400`, not
`413`.

- **Auth:** Household.
- **Body:** `ReceptionPrefsPatch`

  ```ts
  { reviews_enabled: boolean }
  ```

- **Returns:** `200` `ReceptionPrefs`.

  ```ts
  { reviews_enabled: boolean, rev: number }
  ```

- **Errors:**
  - `400` Malformed body, or a body over the limit.
  - `503` Setting unavailable.

### `GET /api/v1/series/{tmdb_id}`

**Series detail with seasons and the active season's episodes.** Accepts
[speculative requests](#speculative-requests).

`{tmdb_id}` may also be an IMDb ID (`tt…`), for a `series:tt…` card. The Brain finds the show's TMDb ID, answers under
it (`item.id` is `series:<tmdb>`) and keeps the ID that was asked for in `item.ids.imdb`. Without a TMDb key, or for a
show TMDb does not know, `item.id` stays `series:tt…` and the episodes are Cinemeta's. `/api/v1/media/movie:tt…`
answers under the TMDb ID in the same way.

For a `series:lshow_…` card, `{tmdb_id}` is the local show ID: `lshow_` and 16 lowercase hex digits. Such a show exists
only in a local library, as a folder whose `tvshow.nfo` has a title and no catalog ID. Its seasons, episodes and artwork
come from `.nfo` files and images on disk. No catalog or online source is asked about it.

With no enabled local library or media server, the Brain shows the full catalog. Once a library or server
is enabled, both series endpoints automatically filter episodes if the profile disallows external sources
or the Brain has no external playback source. The viewer sees only episodes available to them from online
local libraries, Jellyfin, Plex or WebDAV, even if that leaves the list empty.

With external playback, the default is the full catalog.
Pass `?owned_only=1` or `?owned_only=true` to filter a show with at least one owned episode. A Discovery
title with no owned episodes keeps its full catalog in this mode.

On series and work detail, `item.owned` reports whether the viewer has a copy and `item.ended` reports
whether the show has ended. An airing or upcoming sequel keeps the anime franchise open. An omitted
field means unknown. An explicit `false` replaces any previous value on the card.

The filtered list opens on the most recently played owned season, otherwise the first regular season,
or Specials if that's all the viewer owns. Counts, resume points and `next_up` follow the filtered list.
Episode numbers stay the same, so the first two entries can be Season 3 episodes 2 and 4.
When filtering is automatic, the next episode of a series in Continue Watching comes from the same list.

Add `?inline_specials=1` or `?inline_specials=true` to include local specials in viewing order. Omit the option
or set it to `0` or `false` to list only each season’s own episodes. The same option applies to the season endpoint.

A special can appear in both Specials and a regular season. For example, a movie before Season 2 opens
as `{"season":0,"episode":1,"display_season":2}`. The optional `display_season` on an episode, `next_up`,
or Continue Watching’s `up_next` tells the player which list to follow. Keep the returned order and pass
the hint through `play_media` or a throw plan. Resolve streams, report progress and mark watched with
the original `season` and `episode`. Season counts and bulk edits cover only that season’s own episodes.

The Brain reads `airsbefore_season`, `airsbefore_episode`, `airsafter_season` and Kodi’s
`displayseason` / `displayepisode` from local episode files the viewer can access. A missing episode
number places the special at the start. A numbered placement precedes the first episode at or above
that number, or follows the last episode if none qualifies. A missing target season leaves it in Specials.

- **Auth:** Household.
- **Returns:** `200` `SeriesDetailResponse`. Series detail; `204` speculative request declined
  (`X-Velvet-Prefetch: 1` only).

  ```ts
  {
    item: MediaItem, seasons: SeasonSummary[], active_season: number, episodes: EpisodeItem[],
    next_up: NextUpEpisode | null, extras?: ExtraItem[]
  }
  ```

- **Errors:**
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` `NO_EPISODE_LIST`: nothing lists the episodes of this IMDb-only show, or no available library holds
    this local show.
  - `502` `UPSTREAM_ERROR`.

### `GET /api/v1/series/{tmdb_id}/season/{season}`

**Episodes of one season.** Season `0` is specials. `{tmdb_id}` may be an IMDb ID or a local show ID, as above;
`tmdb_id` in the reply is `0` while the show has none.

Use the same `owned_only=1` or `owned_only=true` setting as series detail. The Brain checks ownership
across the whole show. A season with no owned episodes returns an empty list when filtering applies.
Use `?inline_specials=1` or `?inline_specials=true` to request the same viewing order as series detail.
Season 0 always returns the canonical list without a `display_season` hint.

- **Auth:** Household.
- **Returns:** `200` `SeasonEpisodesResponse`.

  ```ts
  { media_id: string, tmdb_id: number, season: number, name: string, episodes: EpisodeItem[] }
  ```

- **Errors:**
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` `NO_EPISODE_LIST`: nothing lists this season of an IMDb-only or local show.
  - `502` `UPSTREAM_ERROR`.

### `GET /api/v1/series/{tmdb_id}/season/{season}/episode/{episode}/segments`

**Intro, recap and credits markers for an episode.**

- **Auth:** Household.
- **Query:**
  - `actual_duration_ms` (number): Duration of the playing file, 1 to 86400000.
  - `mal_id` (number): MyAnimeList ID. Send together with `mal_episode`.
  - `mal_episode` (number): MyAnimeList episode number.
- **Returns:** `200` `EpisodeSegmentsResponse`. Markers. Empty when nothing is known.

  ```ts
  {
    segments: SkipSegment[], outro_start_ms?: number, chapters?: ChapterMarker[], timeline?: TimelineMarker[],
    reference_duration_ms?: number, rejected_sources?: ("chapter" | "intro_db" | "ani_skip" | "user")[],
    suppress_up_next?: boolean
  }
  ```

- **Errors:** `400` a zero coordinate, or an out-of-range duration.

### `POST /api/v1/series/{tmdb_id}/season/{season}/episode/{episode}/segments`

**Merge the file's own chapters into the markers.** Up to 256 chapters and 64 user markers. The input shapes
this reply only. Body limit 256 KiB.

- **Auth:** Household.
- **Query:**
  - `actual_duration_ms` (number): Duration of the playing file, 1 to 86400000.
  - `mal_id` (number): MyAnimeList ID. Send together with `mal_episode`.
  - `mal_episode` (number): MyAnimeList episode number.
- **Body:** `TimelineInput`

  ```ts
  { chapters?: ChapterMarker[], user_markers?: UserMarker[] }
  ```

- **Returns:** `200` `EpisodeSegmentsResponse`.

  ```ts
  {
    segments: SkipSegment[], outro_start_ms?: number, chapters?: ChapterMarker[], timeline?: TimelineMarker[],
    reference_duration_ms?: number, rejected_sources?: ("chapter" | "intro_db" | "ani_skip" | "user")[],
    suppress_up_next?: boolean
  }
  ```

- **Errors:**
  - `400` Bad coordinates or timeline input.
  - `413` Body over the limit.

### `GET /api/v1/works/by-media/{media_id}`

**Work detail and franchise order by media ID.** Accepts [speculative requests](#speculative-requests).
Supports the same `owned_only`, `inline_specials` and `split_specials` options as work detail by work ID.

- **Auth:** Household.
- **Returns:** `200` `WorkDetailResponse`. Work detail; `204` speculative request declined
  (`X-Velvet-Prefetch: 1` only).

  ```ts
  {
    work_id: number, item: MediaItem, anilist_id?: number, mal_id?: number, audio_mode: string,
    pinned_group?: string, pinned_hash?: string, spine: FranchiseSpineEntry[], active_work_id: number,
    units: WorkUnitItem[], total_units: number, specials_count: number, next_up?: WorkNextUp,
    extras?: ExtraItem[]
  }
  ```

- **Errors:**
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` No work for this title.

### `GET /api/v1/works/{work_id}`

**Work detail and franchise order.** Accepts [speculative requests](#speculative-requests).

The same automatic library filtering as series detail applies here and on the units endpoint. With
external playback, `?owned_only=1` or `?owned_only=true` limits the franchise to owned parts and episodes
unless the viewer owns nothing in the franchise. The Brain chooses `active_work_id` and `next_up` from
the filtered order. Use `active_work_id` for subsequent pages of the open part.

Pass `?inline_specials=1` or `?inline_specials=true` to include owned Season 0 extras in viewing order.
Their `unit_kind` is `special` and their `unit` is the original special number. They count toward
`total_units` but leave regular episode counts unchanged. If a filtered part contains only specials,
the Brain shows them even when the option is off. The full catalog adds only extras that an
`.nfo` file describes or places.

A work can be linked to several TMDb shows, each with its own `S00E01`. The first show's specials keep their
numbers. Those of the second count from 10001 and those of the third from 20001, up to the sixth, so show
`unit % 10000` and send `unit` as it is. Shows count in the order they were first linked, and keep their place when
another link comes or goes: a work whose first show is no longer linked can have specials from 10001 only. A special
is listed by one part of the franchise, and only that work resolves and plays it. Streams are looked up under the
show's own ids and number (`S00E01` for 10001).

Clients with a place of their own for specials add `split_specials=1` (or `true`). `units` and `total_units`
then hold the regular episodes and, with `inline_specials=1`, only the specials an `.nfo` file places between
them, as on series detail. `specials_count` is the number of owned Season 0 episodes in the whole franchise,
placed ones included, whatever the options. List them with
`GET /api/v1/works/{work_id}/units?scope=specials`. Without `split_specials` nothing changes: every special
stays in the one list.

Every owned episode is listed. When a library or media server divides a show into other seasons than TMDb
(Sonarr and most servers follow TVDB), its files are matched by their place in the whole run, but only if both
numberings are known to line up. A file that can't be matched comes after the last episode of the show's first
part, and resolves and plays like any other unit. Its `title` starts with its own number, such as `S02E05`. Its
`unit` is never one of the work's own episodes, or another file's:

- Season times 1000 plus episode, so `S02E05` is 2005, as long as nothing else can have that number.
- 60000 plus the number, up to 61999, for a file named just `15`. An `S01E15` next to it is still 1015.
- Otherwise a number from 62000 to 65535. That happens from episode 1000 and season 60 on, for files of the work's
  second TMDb show, and for seasons whose thousand the work's own episodes reach (`S01E01` of a work with 1100
  episodes). In a work with more than one TMDb show it happens from season 10 on: 10000 to 59999 are only ever
  specials there.

Don't compute a file's season or episode from `unit`. What was watched under such a number never counts toward
`watched_count` or `in_progress_unit` of the full catalog, not even once the file or its library is gone.

- **Auth:** Household.
- **Returns:** `200` `WorkDetailResponse`. Work detail; `204` speculative request declined
  (`X-Velvet-Prefetch: 1` only).

  ```ts
  {
    work_id: number, item: MediaItem, anilist_id?: number, mal_id?: number, audio_mode: string,
    pinned_group?: string, pinned_hash?: string, spine: FranchiseSpineEntry[], active_work_id: number,
    units: WorkUnitItem[], total_units: number, specials_count: number, next_up?: WorkNextUp,
    extras?: ExtraItem[]
  }
  ```

- **Errors:**
  - `400` `work_id` is not positive.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` Unknown work.

### `GET /api/v1/works/{work_id}/units`

**A slice of a work's episodes.**

- **Auth:** Household.
- **Query:**
  - `owned_only=1` or `owned_only=true` applies the franchise ownership rule above.
  - `inline_specials=1` or `inline_specials=true` includes specials as on work detail.
  - `split_specials=1` or `split_specials=true` leaves only placed specials in, as on work detail.
  - `scope=specials`, or `season=0`, lists every owned Season 0 episode of the franchise instead. The list is the
    same from any of its works, and the options above don't apply. Play a special, and save its progress, as
    season `0` of the work its own `work_id` names.
  - `from` is the one-based position after filtering and inserting specials. Default `1`.
    Keep the options unchanged across pages. `total` counts entries in that order.
  - `limit` (number): 1 to 100. Default `24`.
- **Returns:** `200` `WorkUnitsResponse`.

  ```ts
  { work_id: number, from: number, limit: number, total: number, units: WorkUnitItem[] }
  ```

- **Errors:**
  - `400` `work_id` is not positive, or `scope` or `season` has another value.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` Unknown work.

### `GET /api/v1/works/{work_id}/units/{unit}/timeline`

**Markers for one unit of a work.**

- **Auth:** Household.
- **Query:**
  - `actual_duration_ms` (number): Duration of the playing file, 1 to 86400000.
  - `mal_id` (number): MyAnimeList ID. Send together with `mal_episode`.
  - `mal_episode` (number): MyAnimeList episode number.
- **Returns:** `200` `EpisodeSegmentsResponse`.

  ```ts
  {
    segments: SkipSegment[], outro_start_ms?: number, chapters?: ChapterMarker[], timeline?: TimelineMarker[],
    reference_duration_ms?: number, rejected_sources?: ("chapter" | "intro_db" | "ani_skip" | "user")[],
    suppress_up_next?: boolean
  }
  ```

- **Errors:**
  - `400` Bad coordinates or duration.
  - `404` Unknown work or unit.

### `POST /api/v1/works/{work_id}/units/{unit}/timeline`

**Merge the file's own chapters into a unit's markers.** Same limits as the episode form.

- **Auth:** Household.
- **Query:**
  - `actual_duration_ms` (number): Duration of the playing file, 1 to 86400000.
  - `mal_id` (number): MyAnimeList ID. Send together with `mal_episode`.
  - `mal_episode` (number): MyAnimeList episode number.
- **Body:** `TimelineInput`

  ```ts
  { chapters?: ChapterMarker[], user_markers?: UserMarker[] }
  ```

- **Returns:** `200` `EpisodeSegmentsResponse`.

  ```ts
  {
    segments: SkipSegment[], outro_start_ms?: number, chapters?: ChapterMarker[], timeline?: TimelineMarker[],
    reference_duration_ms?: number, rejected_sources?: ("chapter" | "intro_db" | "ani_skip" | "user")[],
    suppress_up_next?: boolean
  }
  ```

- **Errors:**
  - `400` Bad coordinates or timeline input.
  - `404` Unknown work or unit.
  - `413` Body over the limit.

### `GET /api/v1/works/{work_id}/prefs`

**Audio mode for a franchise.**

- **Auth:** Household.
- **Returns:** `200` `WorkPrefsResponse`.

  ```ts
  { work_id: number, audio_mode: string }
  ```

- **Errors:**
  - `400` `work_id` is not positive.
  - `404` Unknown work.

### `POST /api/v1/works/{work_id}/prefs`

**Set the audio mode for a whole franchise.** `audio_mode` is `original`, `sub`, `dub` or `dual`.

- **Auth:** Household.
- **Body:** `WorkPrefsRequest`

  ```ts
  { audio_mode: string }
  ```

- **Returns:** `200` `WorkPrefsResponse`.

  ```ts
  { work_id: number, audio_mode: string }
  ```

- **Errors:**
  - `400` Unknown `audio_mode`.
  - `403` Guest night saves nothing.
  - `404` Unknown work.

### `GET /api/v1/trailer/{kind}/{tmdb_id}`

**Trailer for a title.**

- **Auth:** Household.
- **Returns:** `200` `TrailerResponse`.

  ```ts
  {
    youtube_key: string, stream_url: string | null, mime_type: string | null, width: number | null,
    height: number | null, title: string | null
  }
  ```

- **Errors:**
  - `400` Unknown `kind`.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `502` No trailer could be resolved.

### `GET /api/v1/artwork/{variant}/{filename}`

**Content-addressed artwork.** Use the relative `*_path` values from cards as they are. `?fmt=etc2` returns a
pre-compressed GPU texture for the opaque variants. Successful replies are immutable for a year unless a
transcode is still pending. This route is outside CORS, so load it as an image rather than with `fetch`.

- **Auth:** Public.
- **Query:** `fmt` (`etc2`): Must be the whole query string (`?fmt=etc2`). Ignored for `clearlogo`.
- **Returns:** `200` `image/jpeg`, `image/webp`, `image/png`, `application/vnd.velvet.etc2`.
- **Errors:**
  - `400` Malformed file name.
  - `404` Unknown variant or image.
  - `503` Still downloading. Retry after `Retry-After` (3 seconds).

## Streams and playback

Resolve sources, start a play and report how it went.

### `POST /api/v1/streams/resolve`

**Find and rank sources for a title or episode.** Start `auto_play`. If `auto_fallback_indices` is present,
only those positions in `candidates` may be retried automatically. `X-Velvet-Picker: 1` waits longer for
season pack details in a manual picker. Accepts [speculative requests](#speculative-requests).

For a split episode, `resume_part` pairs the viewer's episode position (`bookmark_secs`) with a seek
inside one file (`start_secs`). Resume only that candidate, even when the seek is under 30 seconds.
If it can't autoplay, start the first part at zero. When the saved file is missing or filtered out,
`resume_from_start: true` tells the player to ignore the episode position even for a whole-file copy.
A positive `start_secs` within one second of the episode bookmark counts as Resume.
Zero means Start Fresh. Other explicit seeks take precedence.

- **Auth:** Household.
- **Body:** [`StreamResolveRequest`](#shared-types) plus `cut?`.
- **Returns:** `200` `ViewerStreamResolveResponse` flattens the ranked sources and optional
  `resume_part` or `resume_from_start` into one [`StreamResolveResponse`](#shared-types) object.
  An empty list is a normal answer. `204` means the Brain declined a speculative request
  (`X-Velvet-Prefetch: 1` only).
- **Errors:**
  - `400` `episode` and `unit` disagree.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `503` `BRAIN_NO_INTERNET`: nothing local, and the Brain is offline.

### `POST /api/v1/streams/play`

**Turn a chosen source into a playable URL.** Send the candidate you picked as `candidate`, plus `media_id`,
`season`, `episode` and `device_id`. Every success returns a `playback_id`: use it in progress and outcome
reports. Prefer `lan_stream_url` when present and fall back to `direct_url`. Treat every returned URL as a secret.

Provider errors may include `provider` and `skip_provider`. Skip that debrid supplier only when
`skip_provider` is true. `SOURCE_UNCACHED` applies to one source. A rate limit can carry `Retry-After`
in seconds and matching `retry_after` and `retry_after_secs` fields. A partial resolve can still
autoplay. Only explain `degraded_providers` when automatic selection falls back to the picker.

A play normally takes the playhead lease too, but a `playback_id` doesn't prove that it did. Guest night never takes
one, and an ordinary play still succeeds if the Brain fails to store the lease.

Without a `media_id`, it depends on the source. A local-library or media-server play gets an ID from its file or item
(`local:<file_id>` or `adapter:<item_uid>`) and takes the lease under that ID. Any other play takes no lease.

Two guards refuse a play with `409 SUPERSEDED` instead of taking the lease from someone else. They apply to every play
that takes a lease. If the Brain had to supply the ID, it checks them after it resolves the source, not before.

- **Recovering.** Send `expected_playback_id`, so a TV that lost its stream can't steal the playhead back from
  another screen.
- **Switching source.** Add `strict_expected_playback_id: true` and a `switch_seq` that rises with every switch.
  `expected_playback_id` must hold the lease on this TV. The one exception is an earlier switch by this TV away
  from that same play: if it hasn't reported progress and its `switch_seq` is lower, the new switch replaces it. A
  switch never replaces one with an equal or higher number.

- **Auth:** Household.
- **Body:** `StreamPlayRequest`

  ```ts
  {
    cut?: string | null, season_choice?: string | null, manual_choice?: boolean,
    confirm_pre_resolved?: PinPlayConfirmation | null, media_id?: string | null, stream_id?: string | null,
    debrid_id?: string | null, debrid_provider?: string | null, info_hash?: string | null,
    file_idx?: number | null, season?: number | null, episode?: number | null, unit?: number | null,
    direct_url?: string | null, candidate?: StreamCandidate | null, device_id?: string | null,
    start_secs?: number | null, start_position_ms?: number | null, skip_head_bytes?: number | null,
    resume_byte_offset?: number | null,
    expected_playback_id?: string | null, strict_expected_playback_id?: boolean, switch_seq?: number | null
  }
  ```

- **Returns:** `200` `StreamPlayResponse`.

  To resume an MKV without a cached seek index, send a positive `start_position_ms`. Also send
  `start_secs` for older Brains. If you already know the Cluster, send `resume_byte_offset` instead.

  For local files and remote files with cached cues, the Brain can return
  `mkv_resume: { time_ms, cluster_offset }`. This is the last cued video keyframe at or before
  the requested time, even if the request falls past the end. The offset counts bytes from the
  start of this file. Read the header at byte zero and seek to that Cluster for this play only.
  Use normal seeking if the hint is absent or the range or file size disagrees.

- **Errors:**
  - `400` No playable reference, or `episode` and `unit` disagree.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title.
  - `409` `SUPERSEDED` (with `reason`, `owner_name`): another screen took over. `PIN_CONFLICT`: the chosen
    print changed. `PROVIDER_CHANGED`, `SOURCE_UNCACHED`, `ADDON_NOT_READY`, `ADDON_P2P_REFUSED`. Or `profile_changed`.
  - `410` `PLAYBACK_EXPIRED`: resolve again. Also returned when a local or adapter file is gone.
  - `429` `PROVIDER_QUOTA`, `PROVIDER_RATE_LIMITED`, `TORBOX_MONTHLY_LIMIT`, `ADDON_RATE_LIMITED`, `ADDON_RETRY_PAUSED`.
  - `502` `PROVIDER_TIMEOUT`, `PROVIDER_UNREACHABLE`, `PROVIDER_AUTH_FAILED`, `PROVIDER_EXPIRED`, `UPSTREAM_ERROR`, `ADDON_ACCOUNT`, `ADDON_SOURCE_GONE`, `ADDON_STREAM_UNSUPPORTED`,
    `ADDON_BASE_URL_MISMATCH`, `ADDON_PLAYBACK_FAILED`.
  - `503` `RESOLVE_BUSY`, `BRAIN_NO_INTERNET`, `MISSING_DEBRID_KEY`, `ADDON_PLAYBACK_BUSY`.

### `POST /api/v1/streams/release`

**Release a playback lease or abandon a source switch.** Send `lease_id`, `abandoned_playback_id` or both.
Releasing an unknown lease is not an error.

Abandoning a switch gives the playhead back to the play it replaced, but only if the abandoned play still holds the
lease on this TV, never reported progress and replaced a play of the same title, episode and viewer on this TV.
Otherwise nothing changes and the reply is still `204`, so don't read `204` as proof that the playhead moved back.

- **Auth:** Household.
- **Body:** `StreamReleaseRequest`

  ```ts
  { lease_id?: string | null, abandoned_playback_id?: string | null, device_id?: string | null }
  ```

- **Returns:** `204` handled.
- **Errors:**
  - `422` Neither ID was sent (empty body), or a field has the wrong type (`text/plain`).
  - `503` Storage failed while restoring the previous play.

### `POST /api/v1/playback/outcome`

**Report how a play actually went.** Feeds the ranker's per-device history. `result` is `ok`, `decoder_error`
or `network_error`. Each `playback_id` records one outcome. An ignored report is still a `200` with
`recorded: false`.

- **Auth:** Household.
- **Body:** `PlaybackOutcomeRequest`

  ```ts
  {
    lease_id?: string | null, playback_id?: string | null, info_hash?: string | null,
    file_idx?: number | null, media_id?: string | null, season?: number | null, episode?: number | null,
    device_id?: string | null, viewer_id?: string | null, result: "ok" | "decoder_error" | "network_error",
    ttff_ms?: number | null, drops_per_min?: number | null, error_code?: string | null,
    watched_secs?: number | null, duration_secs?: number | null
  }
  ```

- **Returns:** `200` `PlaybackOutcomeResponse`.

  ```ts
  { ok: true, recorded: boolean, reason?: string, plays_ok?: number, decoder_fails?: number }
  ```

- **Errors:**
  - `400` Unknown `result` or viewer, a negative measurement, or no `playback_id` for `decoder_error`.
  - `403` The play belongs to another screen.
  - `503` Storage unavailable.

### `GET /api/v1/streams/{playback_id}/tracks`

**Audio and subtitle tracks of a direct play.** For TVs that play the file URL themselves. A TV bearer sees
only its own plays.

- **Auth:** Household.
- **Query:**
  - `externals` (number): `1` also searches online subtitles.
  - `start` (number): Playhead in seconds, to prewarm the first subtitle window.
  - `audio_index` (number): Selected audio track. Ask again when it changes: each `sync_id` belongs to one
    soundtrack.
  - `preferred_subtitle_lang` (string): Preferred subtitle language.
- **Returns:** `200` `DirectTracksResponse`. A subtitle with a `sync_id` can be
  [timed to the file](#get-apiv1subtitlessync).

  ```ts
  {
    playback_id: string, duration_secs: number | null, cues: string, subtitles: WatchSubtitle[],
    auto_subtitle: number | null, audio_tracks: WatchAudioTrack[], audio_index: number | null,
    preferred_subtitle_lang: string | null, externals_pending: boolean
  }
  ```

- **Errors:**
  - `400` Malformed `playback_id`.
  - `403` Another device's play, or an unreachable source.
  - `404` Unknown or expired play.
  - `409` `profile_changed`.
  - `410` `PLAYBACK_EXPIRED`.
  - `503` Storage unavailable.

### `GET /api/v1/streams/{playback_id}/subs/{id}`

**One subtitle track of a direct play as WebVTT.** Take the URL from `subtitles[].vtt_url`. `id` accepts `3`
or `3.vtt`. Embedded tracks are served in 60-second windows around `from`, or 90-second ones with `v`. The
`NOTE velvet from=… until=… complete=…` line names the range a window covers. `complete=1` means nothing follows
it.

- **Auth:** Household.
- **Query:**
  - `from` (number): Title time in seconds, 0 to 86400.
  - `v` (string): `variant` from [`GET /api/v1/subtitles/sync`](#get-apiv1subtitlessync), for the corrected
    timing. Only the device that played the file can use it.
  - `original` (`1`): Published timing. Wins over `v`.
- **Returns:** `200` `text/vtt`, sent with `Cache-Control: private, no-store`.
- **Errors:**
  - `400` Malformed ID, `from` or `original`.
  - `403` Another device's play.
  - `404` Unknown play, track or `v`.
  - `409` `profile_changed`.
  - `410` `PLAYBACK_EXPIRED`.
  - `502` The subtitle could not be read.

### `GET /api/v1/season-plans`

**Recent season pack decisions.**

- **Auth:** Household.
- **Returns:** `200` `SeasonPlansResponse`. Current decisions and remembered prints.

  ```ts
  { plans: SeasonPlan[], remembered: { work_id: number, expected: PinRevision }[] }
  ```

- **Errors:** `500` history unavailable.

### `GET /api/v1/streams/lan/{token}/{filename}`

**LAN-accelerated media bytes.** `lan_stream_url` from a play. Honors a single `Range`. Direct LAN peers only:
proxied and Tailscale requests get `404`.

- **Auth:** URL capability.
- **Returns:** `200` `video/*`. Whole file; `206` `video/*`. Requested range.
- **Errors:**
  - `404` Unknown or expired token, or not a direct LAN peer.
  - `410` Replaced by a newer request for the same play.
  - `416` Unsatisfiable range.
  - `502` Upstream refused.
  - `503` Throttled or shutting down. `Retry-After` may be set, and `X-Velvet-Fault: brain_no_internet` marks
    an outage.
  - `504` Upstream timed out.

### `HEAD /api/v1/streams/lan/{token}/{filename}`

**Size and type of a LAN stream.**

- **Auth:** URL capability.
- **Returns:** `200` headers only.
- **Errors:**
  - `404` Unknown or expired token, or not a direct LAN peer.
  - `410` Replaced by a newer request for the same play.
  - `416` Unsatisfiable range.
  - `502` Upstream refused.
  - `503` Throttled or shutting down. `Retry-After` may be set, and `X-Velvet-Fault: brain_no_internet` marks
    an outage.
  - `504` Upstream timed out.

### `GET /api/v1/streams/lan/telemetry`

**LAN read-ahead counters.**

- **Auth:** Setup.
- **Returns:** `200` `ReadAheadTelemetry`.

## Subtitles

Search online subtitles and follow automatic retiming.

### `POST /api/v1/subtitles/search`

**Search online and local subtitles.** Include `info_hash` and `file_idx` of the playing file for exact
matches. Add `playback_id` and `audio_index` so the results can be timed to the soundtrack that is playing. A
`playback_id` the Brain no longer knows still finds subtitles, without a `sync_id`. Without one, results may carry
a `sync_id` for `sync=` on the file URL instead.

- **Auth:** Household.
- **Body:** `SubtitleSearchRequest`

  ```ts
  {
    kind: "movie" | "series" | "anime", imdb_id?: string | null, tmdb_id?: number | null,
    season?: number | null, episode?: number | null, languages?: string[], filename?: string | null,
    info_hash?: string, file_idx?: number, playback_id?: string | null, audio_index?: number | null
  }
  ```

- **Returns:** `200` `SubtitleSearchResponse`.

  ```ts
  { elapsed_ms: number, subtitles: ExternalSubtitle[] }
  ```

- **Errors:**
  - `403` The play belongs to another device.
  - `502` `UPSTREAM_ERROR`.

### `GET /api/v1/subtitles/file/{filename}`

**Subtitle file.** Use the `url` from a search result. For the version timed to the playing file, add
`v=<variant>` if you searched with a `playback_id`, or `sync=<sync_id>` if you didn't.

- **Auth:** Public.
- **Query:**
  - `v` (string): `variant` from [`GET /api/v1/subtitles/sync`](#get-apiv1subtitlessync). Always answers WebVTT.
  - `sync` (string): `sync_id` from a search without a `playback_id`. An expired one gets the published timing.
  - `original` (`1`): Published timing, whatever `v` or `sync` says.
  - `companion` (`auto`): Merge a matching forced track.
- **Returns:** `200` `text/vtt`, `application/x-subrip`, `text/x-ssa`. With `v` or `sync`, every reply is
  `Cache-Control: private, no-store`.
- **Errors:**
  - `400` Malformed `original`.
  - `404` Unknown file, a `v` or `sync` issued to another device, or a `v` that is unknown, has no correction or
    was made for a file that has since changed.
  - `502` The provider failed.

### `GET /api/v1/subtitles/sync`

**Time a subtitle to the playing file, and read the result.** The first request for a `sync_id` from a play or a
Watch Here session starts the check. Poll while `state` is `pending`, and keep showing the published timing. Only
the device the `sync_id` was issued to can read it. Replies are `Cache-Control: private, no-store`.

| `state` | Meaning |
| --- | --- |
| `pending` | Not decided yet. The play may have only just started, or the decoder may be busy, so ask again, less often as time goes on. |
| `timed` | A correction is ready. Load the subtitle URL again with `variant`. |
| `unchanged` | The published timing is already right. |
| `unavailable` | Nothing could be trusted to correct it. Keep the published timing. |

Pass `variant` as `v` on [direct play](#get-apiv1streamsplayback_idsubsid) and
[file](#get-apiv1subtitlesfilefilename) URLs, and as `timing` on
[Watch Here](#get-apiv1watchsidsubsfile) URLs, where `v` is the media revision. A `sync_id` from a search without
a `playback_id` has no `variant`: fetching the file with `sync=` does the work. How it decides is in
[Subtitles](SUBTITLES.md#automatic-timing).

- **Auth:** Household.
- **Query:** `id` (string, required): `sync_id` from a search result, a direct play's tracks or a `WatchSession`.
- **Returns:** `200` `SubtitleSyncStatus`. `auto_subtitle` is the ID of a subtitle that fits better. Switch to it
  only if the viewer hasn't picked one.

  ```ts
  {
    state: "pending" | "timed" | "unchanged" | "unavailable", source: "audio_vad" | "mkv_cues",
    variant?: string | null, offset_ms?: number | null, from_fps_milli?: number | null, ratio_ppm?: number,
    auto_subtitle?: string | null, reason?: string
  }
  ```

- **Errors:**
  - `400` Missing `id`.
  - `404` Unknown or expired `sync_id`, or another device's.

## History, Saved and Radar

Progress, watched marks, the Saved list and Release Radar.

### `POST /api/v1/progress`

**Report the playhead.** Send the `playback_id` from the play and an `event_seq` that rises with each report.
A writer that lost the playhead still gets `200`, with `applied: false` and a `reason`: `superseded` (with
`owner_name`), `stale`, `guest`, `profile_changed` or `wrong_owner`. Pause on `superseded`; ignore `stale`.
Set `playback_stopped` on the last report to release the lease.

For a split episode, send `part_bookmark` with the current file's candidate ID (1–256 characters)
and the reported position in seconds. When a part ends and another follows, keep the episode
unwatched, cap its percent at 85 and send the next file's ID with `start_secs: 0`. The Brain
pairs that seek with this report's `position_secs`. An accepted report that omits the bookmark
or marks the episode watched clears the saved file. Guest and rejected reports leave it alone.

- **Auth:** Household.
- **Body:** `ProgressReport`

  ```ts
  {
    media_id: string, kind: "movie" | "series" | "anime", title: string, season?: number | null,
    episode?: number | null, position_secs: number, duration_secs?: number | null, percent: number,
    watched: boolean, last_played: string, playback_id?: string | null, event_seq?: number | null,
    viewer_id?: string | null, timer_bookmark_secs?: number | null, device_id?: string | null,
    part_bookmark?: {candidate_id: string, start_secs: number},
    playback_stopped?: boolean, watched_secs?: number | null, lease_id?: string | null
  }
  ```

- **Returns:** `200` `ProgressResponse`.

  ```ts
  {
    ok: true, applied: boolean, reason?: "superseded" | "stale" | "guest" | "profile_changed" | "wrong_owner",
    owner_name?: string, receipt_at?: string
  }
  ```

- **Errors:**
  - `400` No `media_id`, a bad position, an invalid part bookmark or an unknown viewer.
  - `503` Storage unavailable.

### `POST /api/v1/progress/batch`

**Import watch history.** Up to 5,000 items, as an array or as `{ "items": [...] }`. Newer progress is never
overwritten. An item at 95% or more counts as watched.

- **Auth:** Household.
- **Body:** `ProgressBatchRequest`

  ```ts
  WatchProgress[] | { items: WatchProgress[] }
  ```

- **Returns:** `200` `ProgressBatchResponse`.

  ```ts
  { ok: true, received: number, upserted: number }
  ```

- **Errors:**
  - `400` Too many items, or an empty `media_id`.
  - `403` Guest night saves nothing.

### `POST /api/v1/history/remove`

**Remove a title from history.** Keep `removal_id` to undo.

- **Auth:** Household.
- **Body:** `HistoryRemoveRequest`

  ```ts
  { media_id: string }
  ```

- **Returns:** `200` `HistoryRemoveResponse`.

  ```ts
  { removal_id: string, media_id: string, removed_rows: number }
  ```

- **Errors:**
  - `400` Empty `media_id`.
  - `403` Guest night saves nothing.

### `POST /api/v1/history/restore`

**Undo a history removal.**

- **Auth:** Household.
- **Body:** `HistoryRestoreRequest`

  ```ts
  { removal_id: string }
  ```

- **Returns:** `200` `HistoryRestoreResponse`.

  ```ts
  { removal_id: string, media_id: string, restored_rows: number, latest_progress: WatchProgress | null }
  ```

- **Errors:**
  - `400` Empty `removal_id`.
  - `403` Guest night saves nothing.
  - `404` Unknown removal.

### `POST /api/v1/watched`

**Mark or unmark a movie, episode or season.** A season mark without `episodes` covers every aired episode.
Body limit 512 KiB.

- **Auth:** Household.
- **Body:** `MarkWatchedRequest`

  ```ts
  {
    media_id: string, kind: "movie" | "series" | "anime", title?: string, watched: boolean,
    scope: "title" | "episode" | "season", season?: number, episode?: number, episodes?: WatchedEpisodeRef[],
    work_id?: number
  }
  ```

- **Returns:** `200` `MarkWatchedResponse`.

  ```ts
  { ok: boolean, watched: boolean, updated: number }
  ```

- **Errors:**
  - `400` Missing or inconsistent coordinates.
  - `403` Guest night saves nothing.
  - `404` Unknown title.
  - `413` Body over the limit.
  - `502` The episode list could not be fetched.

### `GET /api/v1/saved`

**The Saved list, 30 per page.**

- **Auth:** Household.
- **Query:**
  - `section` (`all` \| `movies` \| `tv` \| `anime` \| `wrestling`): Default `all`.
  - `page` (number): 1-based page. Default `1`.
- **Returns:** `200` `FeedPageResponse`.
- **Errors:**
  - `400` Unknown `section`.
  - `404` The wrestling section is off.

### `POST /api/v1/saved`

**Add or remove a Saved title.** Broadcasts `saved_changed`. Body limit 64 KiB.

- **Auth:** Household.
- **Body:** `SetSavedRequest`

  ```ts
  { media_id: string, kind: "movie" | "series" | "anime", title?: string, saved: boolean, work_id?: number }
  ```

- **Returns:** `200` `SetSavedResponse`.

  ```ts
  { ok: boolean, media_id: string, canonical_key: string, saved: boolean, saved_at?: string }
  ```

- **Errors:**
  - `400` Invalid title.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title. Also returned on Guest night.
  - `413` Body over the limit.

### `GET /api/v1/radar`

**Release Radar entries for this viewer and TV.**

- **Auth:** Household.
- **Returns:** `200` `Radar`.

  ```ts
  { items: RadarEntry[], outcome?: string, coverage?: RadarCoverage }
  ```

- **Errors:** `503` radar unavailable.

### `POST /api/v1/radar`

**Follow, stop or dismiss a release.** `mode` is `copy` (follow a title), `season` (follow a whole season),
`stop` or `dismiss`. Following needs `kind`. Dismissing needs the entry's `revision`, and `milestone` can
limit it to `ready` or `found`. See [Release Radar](PROFILES-AND-RADAR.md#follow-a-release). Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `RadarChangeRequest`

  ```ts
  {
    mode: "copy" | "season" | "stop" | "dismiss", media_id: string, revision?: string | null,
    milestone?: "ready" | "found" | null, kind?: "movie" | "series" | "anime" | null, title?: string,
    work_id?: number | null, season?: number | null, episode?: number | null
  }
  ```

- **Returns:** `200` `Radar`. Updated list. `outcome: "already_available"` means the title was saved, not
  followed.

  ```ts
  { items: RadarEntry[], outcome?: string, coverage?: RadarCoverage }
  ```

- **Errors:**
  - `400` Inconsistent title or coordinates, or a local-only show (`lshow_…`), which has no release to follow.
  - `403` `CONTENT_BLOCKED`: the active profile can't see this title. Also returned for Guest night and
    temporary viewers.
  - `409` The arrival changed, or too many titles are followed. Or `profile_changed`.
  - `413` Body over the limit.
  - `503` Radar unavailable.

### `GET /api/v1/radar/measurements`

**How each matching policy would judge followed titles.** Counts are zero without a selected TV.

- **Auth:** Household.
- **Returns:** `200` `RadarMeasurements`.

  ```ts
  {
    movies: RadarMeasurementComparison, episodes: RadarMeasurementComparison,
    seasons: RadarMeasurementComparison
  }
  ```

- **Errors:** `503` radar unavailable.

## Profiles and preferences

Viewers, PINs, tonight's audience and shared settings.

### `GET /api/v1/profiles`

**Profiles plus the active and default viewer for a TV, or for a browser without one.** This is the bootstrap
read: it ignores a stale `X-Velvet-Profile`. Always includes `household` (Everyone) first and `guest` last.

- **Auth:** Household.
- **Query:**
  - `device_id` (string): TV to describe. Defaults to `X-Velvet-Device`.
  - `viewer_id` (string): without a TV, the viewer the browser last used. Defaults to `X-Velvet-Profile`. `active_id`
    repeats it, or is `household` if that profile is gone or its PIN is due again.
- **Returns:** `200` `Profiles`.
- **Errors:** `503` profile storage unavailable. Keep the current viewer and try again.

### `POST /api/v1/profiles`

**Create or edit a profile.** Omit `id` to create (up to 16). Omitted fields keep their value, and an explicit
`null` clears `max_maturity` or a language. With a household PIN set, send it as `pin` or present an unlock
token. Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `ProfileSaveRequest`

  ```ts
  {
    pin?: string | null, is_kids?: boolean | null, max_maturity?: "g" | "tv_y7" | "pg" | "pg_13" | "r" | null,
    unrated_policy?: "allow" | "allow_in_allowed_libraries" | "block" | null,
    source_policy?: SourcePolicy | null, id?: string | null, name: string,
    avatar?: "initials" | "star" | "moon" | "sun" | "leaf" | null,
    color?: "oxblood" | "bottle" | "ochre" | "rust" | "teal" | null,
    source_matching?: "exact" | "balanced" | "flexible" | null,
    audio_mode?: "original" | "sub" | "dub" | "dual" | null,
    audio_language?: "en" | "ja" | "es" | "fr" | null, subtitle_language?: "en" | "ja" | "es" | "fr" | null,
    import_legacy?: boolean, legacy_name?: string | null
  }
  ```

- **Returns:** `200` `Profile`.
- **Errors:**
  - `400` Invalid name, avatar, color, language or mode, or the limit was reached.
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`).
  - `409` `name_in_use`, or `profile_changed` for an unknown `id`.
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.
  - `503` Profile storage unavailable.

### `GET /api/v1/profiles/sources`

**Libraries a profile can be limited to.**

- **Auth:** Household.
- **Returns:** `200` `ProfileSourcesResponse`. Local libraries and media servers.

  ```ts
  {
    local_libraries: { id: string, name: string, kind: "movies" | "series" | "anime" | "mixed" | "videos", enabled: boolean }[],
    adapters: AdapterSourceSummary[]
  }
  ```

- **Errors:** `503` profile storage unavailable.

### `POST /api/v1/profiles/pin`

**Set, change or clear a PIN.** `profile_id: "household"` is the household PIN that protects settings. Omit
`new_pin` to clear. PINs are 4 to 6 digits. Body limit 8 KiB.

- **Auth:** Household. While no household PIN is set, `profile_id: "household"` also takes an admin or setup token,
  an enrolled phone on a `require_auth` Brain, or [first-run access](#first-run-access). Once it is set, change or
  clear it with `current_pin`, an unlock token, or an admin or setup token.
- **Body:** `ProfilePinRequest`

  ```ts
  { profile_id: string, current_pin?: string | null, new_pin?: string | null }
  ```

- **Returns:** `200` `Ok`.

  ```ts
  { ok: true }
  ```

- **Errors:**
  - `400` Bad PIN format, or a profile that can't have one.
  - `401` `SETUP_TOKEN_REQUIRED`: no household PIN is set and the caller has no setup credential.
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`).
    `VIEWER_TOKEN_REQUIRED` is about the browser's own viewer: no `current_pin` answers it.
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.
  - `503` Profile storage unavailable.

### `POST /api/v1/profiles/unlock`

**Trade a PIN for a short-lived unlock token.** Send the token as `X-Velvet-Parental-Token`. `profile_id`
defaults to `household`. This and `lock` work whoever a browser without a TV is using, even if that viewer's own token
has expired, so leave `X-Velvet-Profile` out. Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `ProfileUnlockRequest`

  ```ts
  { profile_id?: string | null, pin: string }
  ```

- **Returns:** `200` `PinUnlockResponse`.

  ```ts
  { token: string, expires_in_secs: number, scope_profile_id: string }
  ```

- **Errors:**
  - `400` No PIN configured.
  - `403` `PIN_INVALID` (with `attempts_left`, `pin_length`).
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.
  - `503` Profile storage unavailable.

### `POST /api/v1/profiles/lock`

**Revoke the presented unlock token.**

- **Auth:** Household.
- **Returns:** `204` revoked, or there was nothing to revoke.

### `POST /api/v1/profiles/select`

**Switch a TV, or a browser without one, to a viewer.** With a `device_id` the TV must be online. If something is
playing, the switch is refused unless `stop_playback` is true. `expected_profile_id` refuses the switch when the
viewer already changed.

Leave `device_id` out, or send `null` or an empty string, to choose for this browser only. A TV's own bearer always
means that TV. No TV changes, and the reply has no `room_rev`. `expected_profile_id` is then who the browser was
using: `household`, `guest` or a saved profile, `household` if omitted. Anything else is `409 profile_changed`.
Entering a profile with its own PIN always takes that PIN. Leaving a restricted profile takes the Guardian PIN, but only
if the browser says it was on one: see [what this protects](#viewer-and-room-context). The Brain doesn't remember the
choice. `viewer_token` is present only after entering a profile's own PIN. Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `ProfileSelectRequest`

  ```ts
  {
    pin?: string | null, device_id?: string | null, profile_id: string, stop_playback?: boolean,
    expected_profile_id?: string | null
  }
  ```

- **Returns:** `200` `Profiles`.
- **Errors:**
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`). Also returned when a TV names another TV.
  - `409` `device_offline`, `playback_active`, `stop_unconfirmed` or `profile_changed`.
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.

### `POST /api/v1/profiles/default`

**Choose who a TV wakes up as.** `guest` can't be a default. While the Brain runs, a TV keeps the viewer it was
switched to until it sleeps or 4 AM passes, and a title that is playing or paused then holds it until playback ends. A
Brain restart restores the viewer when the TV reconnects, but never past 4 AM, not even for a title that was playing. An
offline TV reports its default. Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `ProfileDefaultRequest`

  ```ts
  {
    pin?: string | null, device_id: string, profile_id: string, stop_playback?: boolean,
    expected_profile_id?: string | null
  }
  ```

- **Returns:** `200` `Profiles`.
- **Errors:**
  - `400` Unknown TV, or a temporary profile.
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`).
  - `409` `profile_changed`.
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.

### `POST /api/v1/profiles/delete`

**Delete a named profile and its history.** Needs `confirm: true`. This can't be undone. Body limit 8 KiB.

- **Auth:** Household.
- **Body:** `ProfileDeleteRequest`

  ```ts
  { pin?: string | null, profile_id: string, confirm: boolean, device_id?: string | null }
  ```

- **Returns:** `200` `Profiles`.
- **Errors:**
  - `400` Not confirmed, or not a named profile.
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`).
  - `409` `playback_active` or `profile_changed`.
  - `413` Body over the limit.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.
  - `503` Profile storage unavailable.

### `POST /api/v1/devices/{device_id}/audience`

**Set tonight's audience by temporary name.** For clients without profiles. Use `POST /api/v1/profiles/select`
for a saved profile. The choice ends when the TV sleeps, at 4 AM or when the Brain restarts.

- **Auth:** Household.
- **Body:** `AudienceSetRequest`

  ```ts
  { audience: Audience, pin?: string | null }
  ```

- **Returns:** `200` `AudienceSetResponse`.

  ```ts
  { ok: true, audience: Audience }
  ```

- **Errors:**
  - `400` `profile_id` was sent, or the name is invalid.
  - `403` `PIN_REQUIRED` (with `pin_target`, `pin_length`) or `PIN_INVALID` (with `attempts_left`,
    `pin_length`). Also returned when a TV names another TV.
  - `409` `playback_active`, `that TV is asleep` or `profile_changed`.
  - `429` `PIN_LOCKED`: wait `retry_after` seconds.

### `GET /api/v1/household/prefs`

**Shared Lights out time.**

- **Auth:** Household.
- **Returns:** `200` `HouseholdPrefs`.

  ```ts
  { lights_out_mins: number | null, is_default: boolean, rev: number }
  ```

### `POST /api/v1/household/prefs`

**Change Lights out.** Minutes after local midnight, from 17:00 through 04:00 (`1020`-`1439`, `0`-`240`, or
`1440` for midnight). `null` turns it off. Broadcasts `household_prefs`.

- **Auth:** Household.
- **Body:** `HouseholdPrefsPatch`

  ```ts
  { lights_out_mins?: number | null, only_if_default?: boolean }
  ```

- **Returns:** `200` `HouseholdPrefs`.

  ```ts
  { lights_out_mins: number | null, is_default: boolean, rev: number }
  ```

- **Errors:** `400` malformed, or outside the evening window.

### `GET /api/v1/playback/prefs`

**Subtitle, audio and playback preferences of the viewer.**

- **Auth:** Household.
- **Returns:** `200` `PlaybackPrefs`.

### `POST /api/v1/playback/prefs`

**Change playback preferences.** Send only what changes. Broadcasts `playback_prefs`.

- **Auth:** Household.
- **Body:** `PlaybackPrefsPatch`

  ```ts
  {
    subtitle_default?: "on" | "forced_only" | "off",
    subtitle_lang?: "device_default" | "en" | "ja" | "es" | "fr", subtitle_translate_foreign?: boolean,
    subtitle_style?: "minimal" | "glass" | "cinema" | "high_contrast",
    subtitle_opacity?: "subtle" | "default" | "solid", subtitle_color?: "white" | "ivory" | "gold",
    subtitle_size?: "small" | "default" | "large", subtitle_position?: "low" | "default" | "raised",
    subtitle_stream_styling?: "velvet" | "as_authored", subtitle_speaker_sfx?: boolean,
    audio_lang?: "original" | "device_default" | "en" | "ja" | "es" | "fr", volume_leveling?: boolean,
    seek_step_secs?: 10 | 15 | 30, auto_play_next?: boolean,
    skip_segments?: "ask" | "auto_intros" | "auto_all" | "off", chapters?: boolean,
    blur_unwatched_episodes?: boolean
  }
  ```

- **Returns:** `200` `PlaybackPrefs`.
- **Errors:**
  - `400` Unknown value, or a temporary viewer.
  - `403` Guest night saves nothing.

## Devices

Register a TV's hardware and manage known TVs.

### `POST /api/v1/devices/register`

**Register or refresh a TV's hardware profile.** Returns the effective profile, with any overrides applied.
`dolby_vision_override` is the explicit `supports_dolby_vision` override, or `null` when there is none. The
effective value alone can't show an override that matches what the TV sent. Older Brains omit the field.
For a TV that is already online, only its own WebSocket can change the stored profile.

- **Auth:** Household. Phone bearers are refused.
- **Body:** [`DeviceProfile`](#shared-types).
- **Returns:** `200` `EffectiveDeviceProfile`.

  ```ts
  DeviceProfile & { dolby_vision_override: boolean | null }
  ```

- **Errors:**
  - `400` `device_id`, `name` and `model` must be 1 to 128 bytes.
  - `403` The bearer belongs to another TV or to a phone, or this TV ID is enrolled.
  - `409` Device limit reached. Or `profile_changed`.

### `GET /api/v1/devices`

**Known TVs with state, telemetry and hardware.**

- **Auth:** Setup.
- **Returns:** `200` `ConnectedDeviceSummary[]`.

### `POST /api/v1/devices/{device_id}/profile`

**Override parts of a TV's hardware profile.**

- **Auth:** Setup.
- **Body:** `DeviceProfilePatchRequest`

  ```ts
  {
    name?: string | null, model?: string | null, max_width?: number | null, max_height?: number | null,
    supports_hevc?: boolean | null, supports_av1?: boolean | null, supports_dolby_vision?: boolean | null,
    supports_dv_fel?: boolean, supports_hdr10?: boolean | null,
    audio_output?: "optical_spdif" | "hdmi_earc" | "stereo_pcm" | null, max_bitrate_mbps?: number | null,
    has_hi10p_hw?: boolean, supports_ordered_chapters?: boolean
  }
  ```

- **Returns:** `200` `DeviceProfile`.
- **Errors:**
  - `400` Malformed body, an empty name or a zero dimension.
  - `404` Unknown TV.

### `DELETE /api/v1/devices/{device_id}`

**Forget an offline TV.**

- **Auth:** Setup.
- **Returns:** `200` `DeviceRemovedResponse`.

  ```ts
  { device_id: string, removed: true }
  ```

- **Errors:**
  - `400` Malformed ID.
  - `404` Unknown TV.
  - `409` `DEVICE_ONLINE`: close Velvet on that TV first.

## Plans

Preview an action on a TV, then commit it exactly once.

### `POST /api/v1/plans`

**Preview catch, throw, play or stop.** `catch` needs `from` (the TV) and `screen`. `throw` and `play` need
`to` plus `media` or `session`. `stop` needs `to`. Nothing changes until the commit. A plan lasts 2 minutes,
and reusing `idempotency_key` returns the same plan. See [Plan → Commit](HANDOFF.md#3-plan--commit).

- **Auth:** Household.
- **Body:** `PlanRequest`

  ```ts
  {
    intent: "catch" | "throw" | "play" | "stop", from?: string, to?: string, media?: PlanMedia,
    start_secs?: number, audience?: Audience, idempotency_key?: string, screen?: ScreenCaps,
    night_mix?: boolean, session?: string
  }
  ```

- **Returns:** `200` `PlanResponse`.
- **Errors:**
  - `400` Missing or unknown target, media or session.
  - `403` A TV can plan only for itself. Or `CONTENT_BLOCKED`: the active profile can't see this title.
  - `409` `STALE` (with `state`, `diff`): nothing is playing, or the key was used for another request. Or
    `profile_changed`.
  - `410` `EXPIRED`: the plan under this key lapsed.

### `GET /api/v1/plans/{id}`

**Where a plan stands.** Settles a `sent_unconfirmed` commit once the TV reports back.

- **Auth:** Household.
- **Returns:** `200` `PlanStatus`.

  ```ts
  {
    plan_id: string, intent: "catch" | "throw" | "play" | "stop", state: "planned" | "committed" | "expired",
    expires_at: string, command_id?: string, commit_state?: "confirmed" | "sent_unconfirmed" | "stale",
    result?: unknown
  }
  ```

- **Errors:**
  - `403` Another TV's plan.
  - `404` Unknown plan, or another caller's.

### `POST /api/v1/plans/{id}/commit`

**Carry out a plan once.** Waits up to 8 seconds for the TV. A retry replays the stored result with
`replayed: true`. A committed `catch` returns the watch session. Send
`Accept: application/vnd.velvet.watch-stream` to get the reply and the media in one response; see
[Watch Here media](#framed-watch-stream).

- **Auth:** Household.
- **Body:** `CommitRequest`, optional

  ```ts
  { idempotency_key?: string }
  ```

- **Returns:** `200` `CommitResponse`, `application/vnd.velvet.watch-stream`.
- **Errors:**
  - `403` Another TV's plan. Or `CONTENT_BLOCKED`: the active profile can't see this title.
  - `404` Unknown plan, or another caller's.
  - `409` `STALE` (with `state`, `diff`): the room moved on, the plan expired or the key doesn't match. Or
    `profile_changed`.

## Watch Here control

Play on this phone or computer. The caller must own the session.

### `POST /api/v1/watch`

**Start a session on this browser.** `media.media_id` and measured `screen` capabilities are required. The
Brain picks the source unless `media.stream_id` names one. The playhead isn't taken until `claim`. Supports
`idempotency_key` and the [framed response](#framed-watch-stream).

- **Auth:** Household. TV bearers are refused.
- **Body:** `WatchStartRequest`

  ```ts
  {
    media: PlanMedia, screen: ScreenCaps, start_secs?: number, audience?: Audience, night_mix?: boolean,
    idempotency_key?: string, device_id?: string | null
  }
  ```

- **Returns:** `200` `WatchSession`, `application/vnd.velvet.watch-stream`.
- **Errors:**
  - `400` Missing `media_id`, bad coordinates, audience or key.
  - `403` TV bearer. Or `CONTENT_BLOCKED`: the active profile can't see this title. Or `VIEWER_TOKEN_REQUIRED`:
    the profile's PIN is due again.
  - `404` `NO_SOURCE`. No `code` when a reused `idempotency_key` names another viewer's session.
  - `409` `PLAYING_ELSEWHERE` (with `owner_device`, `owner_name`), `IDEMPOTENCY_CONFLICT`, `ADDON_NOT_READY`,
    `ADDON_P2P_REFUSED`, `PROVIDER_CHANGED`, `SOURCE_UNCACHED` or `profile_changed`.
  - `410` `PLAYBACK_EXPIRED`.
  - `429` `PROVIDER_QUOTA`, `PROVIDER_RATE_LIMITED`, `TORBOX_MONTHLY_LIMIT`, `ADDON_RATE_LIMITED`, `ADDON_RETRY_PAUSED`.
  - `502` The source failed, with the same codes as `POST /api/v1/streams/play`.
  - `503` `MISSING_DEBRID_KEY`, `RESOLVE_BUSY` or `ADDON_PLAYBACK_BUSY`. No `code` when a concurrent start with the same key
    failed (`Retry-After: 1`).

### `GET /api/v1/watch/{sid}`

**Session state with subtitle and audio tracks.**

- **Auth:** Household.
- **Returns:** `200` `WatchSession`.
- **Errors:**
  - `404` Unknown session, or another caller's.
  - `409` `profile_changed`: the session's viewer was deleted.

### `POST /api/v1/watch/{sid}/lease`

**Set the media cookie.** Sets `velvet_watch`, `HttpOnly; SameSite=Strict` and scoped to this session, so
media URLs work without `c=`.

- **Auth:** Household.
- **Returns:** `204` cookie set.
- **Errors:**
  - `404` Unknown session, or another caller's.
  - `409` `profile_changed`: the session's viewer was deleted.

### `POST /api/v1/watch/{sid}/claim`

**Take the playhead at the first frame.** The TV this came from pauses.

- **Auth:** Household.
- **Body:** `WatchClaimRequest`, optional

  ```ts
  { position_secs?: number }
  ```

- **Returns:** `200` `WatchLeaseState`.

  ```ts
  { playback_id: string, epoch: number, owner_name: string, owner_device?: string, position_secs: number }
  ```

- **Errors:**
  - `404` Unknown session, or another caller's.
  - `409` `SUPERSEDED` (with `reason`, `owner_name`): another screen took it. Or `profile_changed`.

### `POST /api/v1/watch/{sid}/release`

**End the session, optionally handing back to the TV.** `undo: true` returns the playhead to the TV, which
resumes.

- **Auth:** Household.
- **Body:** `WatchReleaseRequest`, optional

  ```ts
  { undo?: boolean, position_secs?: number }
  ```

- **Returns:** `200` `WatchReleaseResponse`.

  ```ts
  { ok: true, lease: WatchLeaseState | null }
  ```

- **Errors:** `404` unknown session, or another caller's.

### `POST /api/v1/watch/{sid}/handoff`

**Mint a link for Infuse, VLC or IINA.** The 4-hour ticket opens only `/file`. Replace `{url}` in a player
template with the absolute, URL-encoded link.

- **Auth:** Household.
- **Returns:** `200` `HandoffTicket`.

  ```ts
  { url: string, expires_in: number, players: string[] }
  ```

- **Errors:**
  - `404` Unknown session, or another caller's.
  - `409` `profile_changed`: the session's viewer was deleted.

### `POST /api/v1/watch/{sid}/handoff/revoke`

**Revoke the session's player links.**

- **Auth:** Household.
- **Returns:** `204` revoked.
- **Errors:** `404` unknown session, or another caller's.

### `POST /api/v1/watch/{sid}/audio`

**Switch audio track or night mix.** The reply's `url` carries a new revision; reload the player with it.

- **Auth:** Household.
- **Body:** `WatchAudioRequest`

  ```ts
  { night?: boolean | null, audio_index?: number | null, position_secs?: number | null }
  ```

- **Returns:** `200` `WatchSession`.
- **Errors:**
  - `400` Unknown `audio_index`.
  - `404` Unknown session, or another caller's.
  - `409` Audio can't be switched here (no `code`). Or `profile_changed`.
  - `502` Remux failed.
  - `503` Busy (no `code`): retry after `Retry-After`. Or profile storage is unavailable.
  - `504` Remux timed out.

### `POST /api/v1/watch/{sid}/resume`

**Wake a parked session at a position.**

- **Auth:** Household.
- **Body:** `WatchResumeRequest`, optional

  ```ts
  { position_secs?: number | null }
  ```

- **Returns:** `200` `WatchSession`.
- **Errors:**
  - `404` Unknown session, or another caller's.
  - `409` `profile_changed`: the session's viewer was deleted.

### `POST /api/v1/watch/{sid}/end`

**End the session.**

- **Auth:** Household.
- **Returns:** `204` ended.
- **Errors:** `404` unknown session, or another caller's.

## Watch Here media

Playlists, segments, files and subtitles of a session. Use the URLs from `WatchSession` as they are. `v=` in them is the media revision, and an old one answers `404`.

### `GET /api/v1/watch/{sid}/index.m3u8`

**HLS media playlist.**

- **Auth:** Watch capability.
- **Returns:** `200` `application/vnd.apple.mpegurl`.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `502` Remux failed.
  - `503` Busy. Retry after `Retry-After`.
  - `504` Not ready in time.

### `GET /api/v1/watch/{sid}/master.m3u8`

**HLS master playlist with subtitles.**

- **Auth:** Watch capability.
- **Returns:** `200` `application/vnd.apple.mpegurl`.
- **Errors:** `404` unknown session, wrong capability or a stale revision (`v=`).

### `GET /api/v1/watch/{sid}/stream.mp4`

**Continuous fragmented MP4 for Media Source Extensions.**

- **Auth:** Watch capability.
- **Query:** `from` (number): Title time to start from, in seconds.
- **Returns:** `200` `video/mp4`. Fragmented MP4 that grows while it plays.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `502` Remux failed.
  - `503` Busy. Retry after `Retry-After`.
  - `504` Not ready in time.

### `GET /api/v1/watch/{sid}/init.mp4`

**Initialization segment.**

- **Auth:** Watch capability.
- **Returns:** `200` `video/mp4`.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `502` Remux failed.
  - `503` Busy. Retry after `Retry-After`.
  - `504` Not ready in time.

### `GET /api/v1/watch/{sid}/seg/{file}`

**Media segment of a full-timeline playlist.** `file` is `<n>.m4s`.

- **Auth:** Watch capability.
- **Returns:** `200` `video/iso.segment`.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `502` Remux failed.
  - `503` Busy. Retry after `Retry-After`.
  - `504` Not ready in time.

### `GET /api/v1/watch/{sid}/ev/{generation}/{file}`

**Media segment of a growing playlist.** `file` is `init.mp4` or `<n>.m4s`.

- **Auth:** Watch capability.
- **Returns:** `200` `video/mp4`, `video/iso.segment`.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `502` Remux failed.
  - `503` Busy. Retry after `Retry-After`.
  - `504` Not ready in time.

### `GET /api/v1/watch/{sid}/file`

**Original bytes.** Honors a single `Range`. Also opens with a hand-off ticket in `c=`.

- **Auth:** Watch capability.
- **Returns:** `200` `video/*`. Whole file; `206` `video/*`. Requested range.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `410` The source is gone.
  - `416` Unsatisfiable range.
  - `502` Upstream refused.
  - `503` Busy or ending.
  - `504` Upstream timed out.

### `HEAD /api/v1/watch/{sid}/file`

**Size and type of the original.**

- **Auth:** Watch capability.
- **Returns:** `200` headers only.
- **Errors:**
  - `404` Unknown session, wrong capability or a stale revision (`v=`).
  - `410` The source is gone.
  - `416` Unsatisfiable range.
  - `502` Upstream refused.
  - `503` Busy or ending.
  - `504` Upstream timed out.

### `GET /api/v1/watch/{sid}/subs/{file}`

**Subtitle track.** `file` is `<id>.vtt` for cues or `<id>.m3u8` for an HLS subtitle playlist.

- **Auth:** Watch capability.
- **Query:**
  - `from` (number): Window start in seconds, for `progressive` tracks.
  - `seg` (number): HLS subtitle segment, 0 to 479.
  - `timing` (string): `variant` from [`GET /api/v1/subtitles/sync`](#get-apiv1subtitlessync), for the corrected
    timing. A playlist passes it on to its segments, and leaves out one it doesn't know.
  - `original` (`1`): Published timing. Wins over `timing`.
- **Returns:** `200` `text/vtt`, `application/vnd.apple.mpegurl`.
- **Errors:** `404` unknown session or track, wrong capability, a stale revision (`v=`), an unknown `timing`, or
  cues that could not be read.

## Print pins

Keep one release across a season. See [Print pins](PINS-AND-TIMELINE.md).

### `GET /api/v1/pins/{work_id}`

**The pinned print and its files.**

- **Auth:** Household.
- **Query:** `cut` (WatchCut): Default `default`.
- **Returns:** `200` `PinInventory`.

  ```ts
  { pin: PrintPin, files: PinFile[] }
  ```

- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/upsert`

**Pin a print.** Send the current revision as `expected` to replace one. `ignored_file_indices` lists files
that aren't episodes. Body limit 6 MiB.

- **Auth:** Household.
- **Body:** `PinUpsertRequest`

  ```ts
  {
    cut?: WatchCut, scope?: "work" | "franchise", info_hash: string, provider_id: string,
    release_group?: string, curation_tier?: "none" | "alt" | "best",
    numbering_scheme?: "season_ep" | "cour_relative" | "absolute", expected?: PinRevision | null,
    season_num?: number | null, files: InventoryFile[]
  }
  ```

- **Returns:** `200` `PinUpsertResponse`.

  ```ts
  { pin: PrintPin, files: PinFile[], ignored_file_indices: number[] }
  ```

- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.
  - `413` Body over the limit.
  - `501` `PIN_EXACT_PROVIDER_UNAVAILABLE`.

### `POST /api/v1/pins/{work_id}/clear`

**Remove the pin.**

- **Auth:** Household.
- **Body:** `PinClearRequest`

  ```ts
  { cut?: WatchCut, expected: PinRevision }
  ```

- **Returns:** `204` removed.
- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/lookup`

**Which pinned file holds a unit?**

- **Auth:** Household.
- **Body:** `PinLookupRequest`

  ```ts
  {
    unit_kind: "episode" | "special" | "film" | "recap", season_num?: number | null, unit: number,
    cut?: WatchCut
  }
  ```

- **Returns:** `200` `PinHit`.

  ```ts
  { pin: PrintPin, file: PinFile, unit: PinUnit }
  ```

- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/next`

**The pinned file for the next unit.** `from` selects the form: `unit`, `binding` or `target`.

- **Auth:** Household.
- **Body:** `PinNextRequest`

  ```ts
  { cut?: WatchCut } & (
    | { from: "unit", current: PinUnit }
    | { from: "binding", pin_playback_id: string }
    | { from: "target", target: PinUnit }
  )
  ```

- **Returns:** `200` `PinHit`.

  ```ts
  { pin: PrintPin, file: PinFile, unit: PinUnit }
  ```

- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/quarantine`

**Report a defective file.** `from` selects the form: `binding` or `active`.

- **Auth:** Household.
- **Body:** `PinQuarantineRequest`

  ```ts
  { reason: "wrong_content" | "inventory_mismatch" | "corrupt_container" } & (
    | { from: "binding", pin_playback_id: string }
    | { from: "active", cut?: WatchCut, expected: PinRevision, file_idx: number }
  )
  ```

- **Returns:** `204` quarantined.
- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/forgive`

**Withdraw a defect report.**

- **Auth:** Household.
- **Body:** `FileIdentity`

  ```ts
  { info_hash: string, file_path: string, byte_length: number }
  ```

- **Returns:** `204` forgiven.
- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.

### `POST /api/v1/pins/{work_id}/resolve`

**Resolve a playable URL for a pinned file.** `intent` selects the form: `credits_window`, `start` or
`resume`. `stage_for_play=true` with `credits_window` returns a one-use `stage_id` to confirm through
`confirm_pre_resolved` on `POST /api/v1/streams/play`.

- **Auth:** Household.
- **Query:** `stage_for_play` (boolean): Return a `stage_id`. Default `false`.
- **Body:** `PinResolveRequest`

  ```ts
  | { intent: "credits_window", cut?: WatchCut, target: PinUnit }
  | {
    intent: "start", cut?: WatchCut, target: PinUnit, expected: PinRevision, pin_playback_id: string,
    confirm_pre_resolved?: PinSelection | null
  }
  | { intent: "resume", pin_playback_id: string }
  ```

- **Returns:** `200` `PinResolveResponse`.

  ```ts
  {
    stage_id?: string, pin_hit: PinHit, resolved_at: string, primary?: ResolvedPinUrl,
    fallback_url?: ResolvedPinUrl, lease_id?: string
  }
  ```

- **Errors:**
  - `400` Invalid work, unit, hash or ID.
  - `404` `PIN_NOT_FOUND`.
  - `409` `PIN_CONFLICT` or `PIN_QUARANTINED`. Or `profile_changed`.
  - `501` `PIN_EXACT_PROVIDER_UNAVAILABLE`.
  - `502` `PIN_PROVIDER_ERROR`.
  - `503` `PIN_PROVIDER_BUSY`.

## Libraries and relayed media

Local folders, media servers and addon streams.

### `GET /api/v1/local/libraries`

**Local library status.** Host paths are left out. The setup form includes them.

- **Auth:** Household.
- **Returns:** `200` `LocalLibrariesResponse`.

  ```ts
  {
    libraries: { id: string, name: string, kind: "movies" | "series" | "anime" | "mixed" | "videos", enabled: boolean, removable: boolean, status: string, last_scan_at: string | null, scan_ms: number | null, issue?: { code: string, message: string, hint: string | null } }[]
  }
  ```

- **Errors:** `500` inventory unavailable.

### `POST /api/v1/local/rescan`

**Rescan every local library.**

- **Auth:** Household.
- **Returns:** `200` `LocalLibrariesResponse`.

  ```ts
  {
    libraries: { id: string, name: string, kind: "movies" | "series" | "anime" | "mixed" | "videos", enabled: boolean, removable: boolean, status: string, last_scan_at: string | null, scan_ms: number | null, issue?: { code: string, message: string, hint: string | null } }[]
  }
  ```

- **Errors:** `500` inventory unavailable.

### `GET /api/v1/local/unmatched`

**Playable files without a catalog match.** Pass `next` back as `after` until it is `null`. Extras and files of `videos`
libraries are never matched, so they are not listed.

Each file includes a `hint` for correcting its title or year. `candidates` lists cached TMDb suggestions
and can be empty. Reading this page does not start a new TMDb search.

- **Auth:** Household.
- **Query:**
  - `after` (string): `next` from the previous page.
  - `limit` (number): 1 to 200. Default `100`.
  - `library_id` (string): Only this library.
- **Returns:** `200` `LocalUnmatchedResponse`.

  ```ts
  {
    items: {
      media_id: string, file_id: string, uid: string, library_id: string, title: string, year: number | null,
      kind: string, filename: string, size_bytes: number, units: LocalUnit[], hint: string,
      candidates: { tmdb_id: number, title: string, year: number | null }[]
    }[],
    next: string | null
  }
  ```

- **Errors:**
  - `400` Malformed cursor or `library_id`.
  - `500` Inventory unavailable.

### `POST /api/v1/local/revoke`

**Revoke a local media or subtitle URL.** `ticket` is the `t` value of the URL.

- **Auth:** Household.
- **Body:** `LocalTicketRevokeRequest`

  ```ts
  { file_id: string, ticket: string }
  ```

- **Returns:** `204` revoked.
- **Errors:** `404` unknown ticket.

### `POST /api/v1/adapters/revoke`

**Revoke a media-server URL.** `uid` is the ID in the URL path and `ticket` its `t` value.

- **Auth:** Household.
- **Body:** `AdapterTicketRevokeRequest`

  ```ts
  { uid: string, ticket: string }
  ```

- **Returns:** `204` revoked.
- **Errors:** `404` unknown ticket.

### `GET /api/v1/local/media/{file_id}`

**Local video file.** Honors a single `Range`. Tickets last 6 hours and stop working when the Brain restarts.
`HEAD` works too.

- **Auth:** Media ticket.
- **Returns:** `200` `video/*`. Whole file; `206` `video/*`. Requested range.
- **Errors:**
  - `404` Missing, expired or revoked ticket.
  - `409` The file changed since the ticket was issued.
  - `410` The file or its library is gone.
  - `416` Unsatisfiable range.
  - `503` Shutting down.

### `GET /api/v1/local/subs/{file_id}/{idx}`

**Local subtitle file.**

- **Auth:** Media ticket.
- **Query:** `companion` (`auto`): Merge a matching forced track.
- **Returns:** `200` `text/vtt`, `application/x-subrip`, `text/x-ssa`.
- **Errors:**
  - `404` Missing, expired or revoked ticket.
  - `409` The file changed since the ticket was issued.
  - `410` The file or its library is gone.
  - `422` Unreadable subtitle.

### `GET /api/v1/adapters/media/{variant_uid}`

**Video from Jellyfin, Plex or WebDAV.** Honors a single `Range`. Tickets last 6 hours.

- **Auth:** Media ticket.
- **Returns:** `200` `video/*`. Whole file; `206` `video/*`. Requested range.
- **Errors:**
  - `404` Missing, expired or revoked ticket.
  - `409` The file changed since the ticket was issued.
  - `410` The file or its library is gone.
  - `416` Unsatisfiable range.
  - `502` The media server refused.
  - `503` Too many streams, or shutting down.
  - `504` The media server timed out.

### `HEAD /api/v1/adapters/media/{variant_uid}`

**Size and type of a media-server video.**

- **Auth:** Media ticket.
- **Returns:** `200` headers only.
- **Errors:**
  - `404` Missing, expired or revoked ticket.
  - `409` The file changed since the ticket was issued.
  - `410` The file or its library is gone.
  - `416` Unsatisfiable range.
  - `502` The media server refused.
  - `503` Too many streams, or shutting down.
  - `504` The media server timed out.

### `GET /api/v1/adapters/subs/{variant_uid}/{idx}`

**Subtitle from a media server.**

- **Auth:** Media ticket.
- **Returns:** `200` `text/vtt`, `application/x-subrip`, `text/x-ssa`.
- **Errors:**
  - `404` Missing, expired or revoked ticket.
  - `409` The file changed since the ticket was issued.
  - `422` Unreadable subtitle.
  - `502` The media server refused.

### `GET /api/v1/addons/media/{relay_id}`

**Video relayed from an addon.** `direct_url` of a play whose addon serves its own video. End it by releasing
the play's `lease_id`.

- **Auth:** Media ticket.
- **Returns:** `200` `video/*`. Whole file; `206` `video/*`. Requested range.
- **Errors:**
  - `404` Unknown, expired or released stream, or a bad grant.
  - `416` Unsatisfiable range.
  - `502` The addon refused.
  - `503` Too many streams, or shutting down.
  - `504` The addon timed out.

### `HEAD /api/v1/addons/media/{relay_id}`

**Size and type of a relayed video.** Answered from the resolved size, without asking the addon. A `Range` is
ignored.

- **Auth:** Media ticket.
- **Returns:** `200` headers only.
- **Errors:** `404` unknown, expired or released stream, or a bad grant.

## Setup and administration

Credentials, addons, media servers, local libraries and plugins.

### `GET /api/v1/setup/status`

**What still needs configuring.** `setup_unlocked` says whether this caller may use the setup routes. Account
details appear only when it is true.

- **Auth:** Public.
- **Returns:** `200` `SetupStatusResponse`.

  ```ts
  {
    needs_setup: boolean, require_auth: boolean, scraper_plugin_installed: boolean,
    debrid_plugin_installed: boolean, playback_addon_configured: boolean, setup_token_required: boolean,
    setup_unlocked: boolean, brain_name?: string, lan_url?: string, slots: SetupSlotInfo[]
  }
  ```

- **Errors:** `403` `PIN_REQUIRED` for a TV on a restricted profile.

### `POST /api/v1/setup/token`

**Mint a temporary setup token and link.**

- **Auth:** Admin.
- **Returns:** `200` `SetupTokenResponse`.

  ```ts
  { token: string, expires_in_secs: number, setup_url: string }
  ```

### `POST /api/v1/setup/secrets`

**Store or clear a provider credential.** `slot` is one of `tmdb`, `trakt`, `mdblist`, `realdebrid`,
`premiumize`, `torbox` or `alldebrid`. Send `value`, or `clear: true` to remove it. `validate: true` checks it
with the provider first. `session_only` with `clear` signs out of Trakt and keeps the app credentials. Values
are never returned.

- **Auth:** First-run.
- **Body:** `SetupSecretUpdateRequest`

  ```ts
  {
    slot: "tmdb" | "trakt" | "mdblist" | "realdebrid" | "premiumize" | "torbox" | "alldebrid",
    value?: string | null, clear?: boolean, session_only?: boolean, validate?: boolean, persist?: boolean
  }
  ```

- **Returns:** `200` `SetupSecretUpdateResponse`.

  ```ts
  { slot: string, configured: boolean, persisted: boolean, validated?: boolean, needs_setup: boolean }
  ```

- **Errors:**
  - `400` `INVALID_SLOT`, or no usable value.
  - `422` `VALIDATION_FAILED`: the provider rejected it.
  - `502` `VALIDATION_FAILED`: the provider is unreachable.

### `POST /api/v1/setup/validate`

**Check a credential without storing it.** Omit `value` to check the stored one. A rejected credential is a
`200` with `valid: false`.

- **Auth:** First-run.
- **Body:** `SetupValidateRequest`

  ```ts
  {
    slot: "tmdb" | "trakt" | "mdblist" | "realdebrid" | "premiumize" | "torbox" | "alldebrid",
    value?: string | null
  }
  ```

- **Returns:** `200` `SetupValidateResponse`.

  ```ts
  {
    slot: string, valid: boolean, status: "missing" | "unchecked" | "ok" | "invalid" | "unreachable",
    account?: ProviderAccountInfo
  }
  ```

- **Errors:** `400` `INVALID_SLOT`, or a malformed body.

### `POST /api/v1/setup/auth/{provider}/start`

**Start Real-Debrid or Trakt sign-in.** Show `user_code` and `verification_url`, then poll every
`interval_secs`.

- **Auth:** First-run.
- **Body:** `DeviceAuthStartRequest`, optional

  ```ts
  { client_id?: string | null, client_secret?: string | null }
  ```

- **Returns:** `200` `DeviceAuthStartResponse`.

  ```ts
  {
    session_id: string, user_code: string, verification_url: string, expires_in_secs: number,
    interval_secs: number
  }
  ```

- **Errors:**
  - `400` `INVALID_SLOT`, or Trakt app credentials are missing.
  - `429` `RATE_LIMITED`: too many sessions.
  - `502` `VALIDATION_FAILED`: the provider failed.

### `POST /api/v1/setup/auth/{provider}/poll`

**Has the user approved?**

- **Auth:** First-run.
- **Body:** `DeviceAuthPollRequest`

  ```ts
  { session_id: string }
  ```

- **Returns:** `200` `DeviceAuthPollResponse`.

  ```ts
  {
    status: "pending" | "authorized" | "expired" | "denied", retry_after_secs: number | null,
    account?: ProviderAccountInfo
  }
  ```

- **Errors:**
  - `400` `INVALID_SLOT`, or a malformed body.
  - `502` `VALIDATION_FAILED`: the provider failed.

### `GET /api/v1/setup/addons`

**Configured Stremio addons.** Never returns addon URLs, which often contain keys.

- **Auth:** Setup.
- **Returns:** `200` `SetupAddonsResponse`.

  ```ts
  { builtin_scrapers: boolean, max_addons: number, addons: AddonInfo[] }
  ```

### `POST /api/v1/setup/addons`

**Add, update or remove an addon.** Omit `id` to add. `clear: true` with only `id` removes. HTTP setup accepts
public HTTPS addons; add LAN addons on the Brain host. `timeout_ms` is 500 to 15000.

`catalogs` picks the catalog shelves shown under Lists, each `<type>:<catalog_id>` with type `movie`, `series`, `tv` or
`anime`, at most 32. It replaces the stored pick: an empty list shows none, and leaving it out keeps the pick. Without
one, a catalog-only addon shows every shelf, and an addon that also serves streams or subtitles shows none. Changing
`url` clears the pick; sending the same one again keeps it. `AddonInfo.catalogs` in the reply lists every shelf the
addon offers. A catalog that cannot be opened without a parameter, such as a search, is not one.

- **Auth:** Setup.
- **Body:** `SetupAddonUpdateRequest`

  ```ts
  {
    id?: string | null, name?: string | null, url?: string, timeout_ms?: number | null, catalogs?: string[],
    clear?: boolean, validate?: boolean, persist?: boolean
  }
  ```

- **Returns:** `200` `SetupAddonUpdateResponse`.

  ```ts
  {
    id: string, addon: AddonInfo | null, removed: boolean, persisted: boolean, validated?: boolean,
    warning?: string
  }
  ```

- **Errors:**
  - `400` `INVALID_ADDON`.
  - `404` `ADDON_NOT_FOUND`.
  - `409` `ADDON_MANAGED_ON_HOST`, `ADDON_LIMIT` or `ADDON_EXISTS`.
  - `422` `VALIDATION_FAILED`: not a usable addon.
  - `429` `RATE_LIMITED`.
  - `502` `VALIDATION_FAILED`: unreachable.

### `POST /api/v1/setup/addons/validate`

**Check an addon and sample its streams.** Send either `id` or `url`. A failed check is a `200` with
`valid: false`. For a configured addon (`id`) that passes, `catalogs` lists its shelves as of now: an empty list means
its manifest has none, and an absent one that this check says nothing about them.

- **Auth:** Setup.
- **Body:** `SetupAddonValidateRequest`

  ```ts
  { id?: string | null, url?: string }
  ```

- **Returns:** `200` `SetupAddonValidateResponse`.

  ```ts
  {
    id?: string, valid: boolean, status: "missing" | "unchecked" | "ok" | "invalid" | "unreachable",
    problem?: string, manifest_name?: string, sample_streams?: number, sample_torrents?: number,
    sample_links?: number, sample_nzb_only?: number, sample_login?: number, sample_base_url_mismatch?: number,
    sample_no_size?: number, sample_unreachable?: number, catalogs?: AddonCatalogChoice[], warning?: string
  }
  ```

- **Errors:**
  - `400` `INVALID_ADDON`.
  - `404` `ADDON_NOT_FOUND`.
  - `429` `RATE_LIMITED`.

### `POST /api/v1/setup/addons/aiomanager/preview`

**Preview addons from AIOManager.** The API key is used once and never stored. Body limit 16 KiB.

- **Auth:** Setup.
- **Body:** `SetupAioManagerPreviewRequest`

  ```ts
  { url: string, api_key: string }
  ```

- **Returns:** `200` `SetupAioManagerPreviewResponse`.

  ```ts
  {
    import_id: string, expires_in_secs: number, source_origin: string, total_remote: number,
    truncated: boolean, configured_addons: number, max_addons: number, remaining_slots: number,
    items: AioManagerPreviewItem[]
  }
  ```

- **Errors:**
  - `400` `INVALID_AIOMANAGER`, or a body that is malformed or over the limit.
  - `422` `AIOMANAGER_KEY_REJECTED` or `AIOMANAGER_INVALID_RESPONSE`.
  - `429` `RATE_LIMITED`.
  - `502` `AIOMANAGER_UNREACHABLE`.

### `POST /api/v1/setup/addons/aiomanager/import`

**Import selected addons from a preview.** `keys` are the `key` values of the preview items. Each result
carries its own `outcome`. Body limit 16 KiB.

- **Auth:** Setup.
- **Body:** `SetupAioManagerImportRequest`

  ```ts
  { import_id: string, keys: number[], validate?: boolean, persist?: boolean }
  ```

- **Returns:** `200` `SetupAioManagerImportResponse`.

  ```ts
  {
    imported_count: number, skipped_count: number, failed_count: number, persisted: boolean,
    results: AioManagerImportItemResult[], addons: AddonInfo[]
  }
  ```

- **Errors:**
  - `400` `INVALID_ADDON`, or a body that is malformed or over the limit.
  - `409` `ADDON_LIMIT` or `IMPORT_IN_PROGRESS`.
  - `410` `ADDON_IMPORT_EXPIRED`.
  - `429` `RATE_LIMITED`.

### `GET /api/v1/setup/adapters`

**Configured media servers.**

- **Auth:** Setup.
- **Returns:** `200` `SetupAdaptersResponse`.

  ```ts
  { max_adapters: number, adapters: AdapterInfo[] }
  ```

### `POST /api/v1/setup/adapters`

**Add, update or remove a media server.** Same `id` and `clear` rules as addons. Public HTTPS servers only;
add LAN servers on the Brain host. Changing the server address needs fresh credentials. `timeout_ms` is 500 to
30000.

`tab_libraries` replaces the list of this server's libraries, by key or name, that have a Library tab of their own. An
empty list mixes them all in again. It changes only where titles are listed: nothing is synced, and nothing that plays
is interrupted. A server with `managed_on_host` refuses it like any other change; set it in `secrets.toml`. WebDAV
servers have no libraries to give a tab, so anything but an empty list is a `400` there.

- **Auth:** Setup.
- **Body:** `SetupAdapterUpdateRequest`

  ```ts
  {
    id?: string | null, kind?: "jellyfin" | "plex" | "webdav" | null, name?: string | null, url?: string,
    token?: string, username?: string, password?: string, user_id?: string, libraries?: string[],
    tab_libraries?: string[], allow_private_network?: boolean, sync_watch_state?: boolean, import_watch_state?: boolean,
    timeout_ms?: number, enabled?: boolean, clear?: boolean, validate?: boolean, persist?: boolean
  }
  ```

- **Returns:** `200` `SetupAdapterUpdateResponse`.

  ```ts
  {
    id: string, adapter: AdapterInfo | null, removed: boolean, persisted: boolean, validated?: boolean,
    warning?: string
  }
  ```

- **Errors:**
  - `400` `INVALID_ADAPTER`.
  - `404` `ADAPTER_NOT_FOUND`.
  - `409` `ADAPTER_MANAGED_ON_HOST`, `ADAPTER_LIMIT` or `ADAPTER_REAUTH_REQUIRED`.
  - `422` `VALIDATION_FAILED`: rejected.
  - `429` `RATE_LIMITED`.
  - `502` `VALIDATION_FAILED`: unreachable.

### `POST /api/v1/setup/adapters/validate`

**Check a media server connection.** Send `id`, or `kind` and `url` with credentials. A failed check is a
`200` with `valid: false`.

- **Auth:** Setup.
- **Body:** `SetupAdapterValidateRequest`

  ```ts
  {
    id?: string | null, kind?: "jellyfin" | "plex" | "webdav" | null, url?: string, token?: string,
    username?: string, password?: string, user_id?: string
  }
  ```

- **Returns:** `200` `SetupAdapterValidateResponse`.

  ```ts
  {
    id?: string, valid: boolean, status: "missing" | "unchecked" | "ok" | "invalid" | "unreachable",
    problem?: string, server_name?: string, server_version?: string, libraries?: string[], lan: boolean,
    warning?: string
  }
  ```

- **Errors:**
  - `400` `INVALID_ADAPTER`.
  - `404` `ADAPTER_NOT_FOUND`.
  - `429` `RATE_LIMITED`.

### `POST /api/v1/setup/adapters/{id}/sync`

**Index a media server now.**

- **Auth:** Setup.
- **Returns:** `200` `AdapterSyncReceipt`.

  ```ts
  {
    id: string, state: "idle" | "syncing" | "ok" | "error", scanned: number, matched: number,
    unmatched: number, started_at: string, finished_at?: string, error?: string
  }
  ```

- **Errors:**
  - `400` `INVALID_ADAPTER`.
  - `404` `ADAPTER_NOT_FOUND`.
  - `422` `VALIDATION_FAILED`: rejected or over a limit.
  - `502` `VALIDATION_FAILED`: unreachable.

### `GET /api/v1/setup/local-libraries`

**Local libraries with paths and diagnostics.**

- **Auth:** Setup.
- **Returns:** `200` `SetupLocalLibrariesResponse`.

  ```ts
  { libraries: SetupLocalLibraryView[], config_writable: boolean, os: string }
  ```

- **Errors:** `500` inventory unavailable.

### `POST /api/v1/setup/local-libraries`

**Add a local library.** Body limit 16 KiB.

`nfo_precedence` decides whose title, plot, dates and artwork a matched title shows. With `fallback`, the default, the
catalog's win and `.nfo` files and local images fill gaps. With `prefer_nfo`, the local ones win. A file with
`<lockdata>true</lockdata>` wins either way.

A `videos` library holds home videos, clips and anything else that is no film or show. Nothing in it is looked up or
matched, whatever the files are called. Each top-level folder is one card, in Collections. `own_tab` gives a library of
any kind a tab of its own instead, and takes its titles out of every other Library section.

- **Auth:** Setup.
- **Body:** `AddLibraryRequest`

  ```ts
  {
    id?: string | null, name: string, path: string, kind: "movies" | "series" | "anime" | "mixed" | "videos",
    enabled?: boolean, removable?: boolean, sentinel?: string | null,
    nfo_precedence?: "fallback" | "prefer_nfo", own_tab?: boolean
  }
  ```

- **Returns:** `201` `SetupLocalLibraryMutationResponse`. Created.

  ```ts
  { library: SetupLocalLibraryView, needs_setup: boolean, setup_completed: boolean }
  ```

- **Errors:**
  - `400` `INVALID_LIBRARY`, or a body that is malformed or over the limit.
  - `409` `CONFIG_NOT_FILE_BACKED`, `LIBRARY_EXISTS`, `LIBRARY_LIMIT`, `OVERLAPPING_ROOT` or `DUPLICATE_ID`.
  - `422` The folder was refused. `code` is the diagnostic code in upper case.

### `POST /api/v1/setup/local-libraries/test`

**Check a folder before adding it.** A folder with problems is a `200` with `ok: false`.
Body limit 16 KiB.

- **Auth:** Setup.
- **Body:** `TestLibraryRequest`

  ```ts
  { path: string, id?: string | null, removable?: boolean, sentinel?: string | null }
  ```

- **Returns:** `200` `LocalLibraryDiagnostic`.

  ```ts
  {
    ok: boolean, status: "ready" | "warning" | "blocked" | "unchecked", os: string, checks: DiagnosticCheck[],
    issue?: DiagnosticIssue, fs_info?: FsInfo, sentinel: SentinelInfo
  }
  ```

- **Errors:**
  - `400` `INVALID_LIBRARY`, or a body that is malformed or over the limit.
  - `429` `RATE_LIMITED` or `PREFLIGHT_BUSY`.

### `PATCH /api/v1/setup/local-libraries/{id}`

**Change a local library.** Send only what changes. `sentinel: null` clears it. Body limit 16 KiB. Changing
`nfo_precedence` rescans the library without stopping what plays from it. Changing `own_tab` needs no scan.

- **Auth:** Setup.
- **Body:** `PatchLibraryRequest`

  ```ts
  {
    name?: string | null, path?: string | null, kind?: "movies" | "series" | "anime" | "mixed" | "videos" | null,
    enabled?: boolean | null, removable?: boolean | null, sentinel?: string | null,
    nfo_precedence?: "fallback" | "prefer_nfo" | null, own_tab?: boolean | null
  }
  ```

- **Returns:** `200` `SetupLocalLibraryMutationResponse`.

  ```ts
  { library: SetupLocalLibraryView, needs_setup: boolean, setup_completed: boolean }
  ```

- **Errors:**
  - `400` `INVALID_LIBRARY`, or a body that is malformed or over the limit.
  - `404` `LIBRARY_NOT_FOUND`.
  - `409` `CONFIG_NOT_FILE_BACKED`, `LIBRARY_EXISTS`, `LIBRARY_LIMIT`, `OVERLAPPING_ROOT` or `DUPLICATE_ID`.
  - `422` The folder was refused. `code` is the diagnostic code in upper case.

### `DELETE /api/v1/setup/local-libraries/{id}`

**Remove a local library.** Files and watch history stay.

- **Auth:** Setup.
- **Returns:** `200` `SetupLocalLibraryDeleteResponse`.

  ```ts
  { id: string, removed: boolean, needs_setup: boolean }
  ```

- **Errors:**
  - `400` `INVALID_LIBRARY`.
  - `404` `LIBRARY_NOT_FOUND`.
  - `409` `CONFIG_NOT_FILE_BACKED`.

### `POST /api/v1/setup/local-libraries/{id}/rescan`

**Rescan one library.** Joins a scan that is already queued (`coalesced: true`).

- **Auth:** Setup.
- **Returns:** `202` `RescanAccepted`. Accepted.

  ```ts
  { id: string, job_id: string, state: string, coalesced: boolean }
  ```

- **Errors:**
  - `400` `INVALID_LIBRARY`.
  - `404` `LIBRARY_NOT_FOUND`.
  - `409` `LIBRARY_DISABLED`.

### `POST /api/v1/setup/local-libraries/files/{file_id}/match`

**Match a file to a title by hand.** Send `tmdb_id`, `imdb_id` or `clear: true`. Body limit 16 KiB.

- **Auth:** Setup.
- **Body:** `SetFileMatchRequest`

  ```ts
  { tmdb_id?: number | null, imdb_id?: string | null, clear?: boolean }
  ```

- **Returns:** `200` `SetFileMatchResponse`.

  ```ts
  {
    file_id: string, library_id: string, media_kind: string, title: string, year: number | null,
    tmdb_id: number | null, imdb_id: string | null, work_id: number | null, match_state: number,
    counts: LocalLibraryCounts
  }
  ```

- **Errors:**
  - `400` `INVALID_FILE_ID`, or a body that is malformed or over the limit.
  - `404` `FILE_NOT_FOUND`.
  - `422` `INVALID_MATCH`; `MATCH_CONFLICT`: the TMDb and IMDb IDs name different titles; `EPISODE_REQUIRED`: a series or anime file has no episode number, so it stays its own `local:` card; or `VIDEO_NOT_MATCHED`: the file is an extra or is in a `videos` library.

### `GET /api/v1/setup/plugins`

**Installed Wasm plugins.**

- **Auth:** Setup.
- **Returns:** `200` `SetupPluginsResponse`.

  ```ts
  { plugins: SetupPluginView[], max_plugins: number }
  ```

- **Errors:** `500` `STORAGE_ERROR`.

### `POST /api/v1/setup/plugins/install`

**Install a verified plugin or pack.** `url` must be public HTTPS. The download is checked against `sha256`,
or against `SHA256SUMS.txt` next to it. A failed load rolls back.
Body limit 16 KiB.

- **Auth:** Setup.
- **Body:** `SetupPluginInstallRequest`

  ```ts
  { url: string, sha256?: string | null }
  ```

- **Returns:** `200` `PluginInstallOutcome`.

  ```ts
  {
    installed: SetupPluginView[], filenames: string[], sha256?: string,
    verification: "explicit_sha256" | "sha256sums_sibling" | "local_path", source_origin?: string,
    reloaded: boolean
  }
  ```

- **Errors:**
  - `400` `INVALID_URL`, or a body that is malformed or over the limit.
  - `409` `ID_RESERVED`, `ID_COLLISION`, `PLUGIN_LIMIT`, `PLUGIN_BUNDLED` or `INSTALL_IN_PROGRESS`.
  - `413` `TOO_LARGE`: the download, not the request body.
  - `422` `CHECKSUM_MISMATCH`, `SUMS_UNAVAILABLE`, `INVALID_ARCHIVE`, `NOT_A_COMPONENT`, `ID_MISMATCH` or
    `ROLLED_BACK`.
  - `429` `RATE_LIMITED`.
  - `500` `ROLLBACK_FAILED` or `STORAGE_ERROR`.
  - `502` `DOWNLOAD_FAILED`.

### `DELETE /api/v1/setup/plugins/{id}`

**Remove a third-party plugin.**

- **Auth:** Setup.
- **Returns:** `200` `SetupPluginDeleteResponse`.

  ```ts
  { id: string, filename: string, removed: boolean, reloaded: boolean }
  ```

- **Errors:**
  - `404` `PLUGIN_NOT_FOUND`.
  - `409` `PLUGIN_BUNDLED` or `INSTALL_IN_PROGRESS`.
  - `422` `ROLLED_BACK`.
  - `500` `ROLLBACK_FAILED` or `STORAGE_ERROR`.

### `POST /api/v1/admin/reload`

**Reload configuration from disk.** Reloads credentials by default. `plugins=1` or `libraries=1` reloads those
instead and needs the admin token itself.

- **Auth:** Setup.
- **Query:**
  - `plugins` (number): `1` reloads plugins.
  - `libraries` (number): `1` reloads local libraries.
- **Returns:** `200` `SetupStatusResponse`.

  ```ts
  {
    needs_setup: boolean, require_auth: boolean, scraper_plugin_installed: boolean,
    debrid_plugin_installed: boolean, playback_addon_configured: boolean, setup_token_required: boolean,
    setup_unlocked: boolean, brain_name?: string, lan_url?: string, slots: SetupSlotInfo[]
  }
  ```

- **Errors:**
  - `400` Unknown parameter, or both set.
  - `401` `SETUP_TOKEN_REQUIRED`, or `UNAUTHORIZED` when the admin token is needed.
  - `409` `CONFIG_NOT_FILE_BACKED`.
  - `422` `velvet.toml` libraries failed validation.

## Web remote and WebSocket

The bundled phone app and the live event socket.

### `GET /`

**Phone remote.** With `enable_web_remote = false` this answers a short HTML notice.

- **Auth:** Public.
- **Returns:** `200` `text/html`.

### `GET /remote`

**Phone remote.**

- **Auth:** Public.
- **Returns:** `200` `text/html`.

### `GET /remote/`

**Phone remote.**

- **Auth:** Public.
- **Returns:** `200` `text/html`.

### `GET /remote/{*path}`

**Phone remote asset.** `{*path}` is one or more segments, slashes included. Assets carry an `ETag` and
honor `If-None-Match`.

- **Auth:** Public.
- **Returns:** `200` `*/*`. Asset; `304` not modified.
- **Errors:** `404` unknown asset (text or HTML).

### `GET /ws/remote`

**Upgrade to the event WebSocket.** See [WebSocket](#websocket-wsremote) for the handshake and frames.

- **Auth:** ticket, TV bearer, or nothing on an open Brain.
- **Query:** `ticket` (string): Single-use ticket from `POST /api/v1/ws/ticket`.
- **Returns:** `101`.
- **Errors:**
  - `401` Missing or invalid credential.
  - `403` Untrusted or malformed `Origin`.
  - `503` 32 connections are already open.

## WebSocket `/ws/remote`

The socket carries live state and remote control. Phones and TVs share it. Each text frame is one JSON object
with a `type`. The Brain sends no acknowledgements, so use [plans](#plans) when you need to know that something
happened.

### Connecting

| Client | How |
| --- | --- |
| Open Brain | Connect to `ws://<brain>:7420/ws/remote` with no credential. |
| Enrolled phone or browser | Mint a ticket and connect with `?ticket=<ticket>`. |
| Enrolled native TV | Send `Authorization: Bearer <tv token>` on the upgrade, or use a ticket. |

Browsers can't set headers on a WebSocket, which is what tickets are for. A phone's bearer is accepted only
through a ticket. Never put a bearer in the URL: `?token=` is refused.

```js
const brain = "velvet.local:7420";
const reply = await fetch(`http://${brain}/api/v1/ws/ticket`, {
  method: "POST",
  headers: { Authorization: `Bearer ${token}` },
});
const { ticket } = await reply.json(); // { ticket: "…", expires_in: 30 }
const socket = new WebSocket(`ws://${brain}/ws/remote?ticket=${ticket}`);
```

A ticket works once, within 30 seconds. Get a new one for every reconnect. Send either a ticket or an
`Authorization` header, not both.

The two requests must also agree on `Origin`: the same value in both, or no `Origin` in either. A page that does
both itself, as above, always matches. A native client leaves it out of both. If something else mints the ticket for
a page, it has to send that page's origin:

```bash
curl -X POST "$BRAIN/api/v1/ws/ticket" -H "Authorization: Bearer $TOKEN" \
  -H "Origin: http://velvet.local:7420"   # the origin of the page that opens the socket
# → {"ticket":"…","expires_in":30}
```

The upgrade fails with `401` for a bad credential, `403` for an untrusted `Origin` and `503` when 32
connections are open.

### After the handshake

1. The Brain sends `device_list`.
2. Phones and open-LAN sockets get `household_prefs`, and `wrestling_prefs` and `reception_prefs` once the
   household has ever set them.
3. A TV sends `register_device`. It gets `household_prefs`, possibly `wrestling_prefs`, and `device_registered`,
   then everyone gets a new `device_list`. If the internet is down, the TV also gets `brain_connectivity`.

A TV must register before anything else it sends counts. One socket can register one device ID.

**Staying connected.** The Brain pings every 15 seconds and closes a socket that stays silent for 45. Any frame
counts, including the pong your library sends for you. Reconnect with backoff, then treat the next `device_list`
as the full truth.

| Close code | Reason | Meaning |
| --- | --- | --- |
| `1008` | `not_device_owner` | This credential can't register that device ID. Don't retry unchanged. |
| `1013` | `device_unavailable` | The ID is in use by a live TV, or the Brain can't add it now. Retry later. |
| `1013` | `slow_client` | You fell 64 frames behind. Reconnect. |
| `4001` | `replaced_by_reconnect` | A newer socket took over this device ID. |

Frames can be up to 64 KiB. The Brain ignores frames it can't parse and frames a client isn't allowed to send.

### Client to Brain

Phones and open-LAN clients can send every frame here, with one exception: a phone's bearer can't register a
device. A TV's bearer can send only `register_device`, `device_state`, `playback_failed` and `device_list`.

Frames with a `target_device_id` go straight to that TV. If it's offline, they are dropped.

```ts
{ type: "register_device", profile: DeviceProfile }
{
  type: "device_state", device_id: string, device_name: string, screen: string,
  now_playing?: NowPlayingState | null, telemetry?: DeviceTelemetry
}
{ type: "playback_failed", device_id: string, code: string }
{ type: "device_list", devices: ConnectedDeviceSummary[] }
{
  type: "play_media", target_device_id: string, viewer_id?: string, media_id: string,
  season?: number | null, episode?: number | null, stream_id?: string | null, season_pick?: string,
  start_secs?: number
}
{ type: "playback_control", target_device_id: string, action: PlaybackAction, seek_secs?: number | null }
{ type: "dpad", target_device_id: string, action: DpadAction, repeat?: boolean }
{ type: "search_text", target_device_id: string, query: string }
{ type: "skip_segment", target_device_id: string, playback_id: string, offer_id: string }
```

Notes:

- **`play_media`** should carry the `viewer_id` you picked the episode for. If the room has another viewer by
  then, or the title is blocked for them, the frame is dropped.
- **`device_state`** counts only from the socket that registered the device. Send it on every screen or playback
  change, and as a regular heartbeat while playing. Set `now_playing` to `null` when playback stops.
- **`device_list`** with `"devices": []` asks for a fresh list.

```json
{ "type": "play_media", "target_device_id": "living-room", "viewer_id": "household",
  "media_id": "series:1399", "season": 1, "episode": 2, "stream_id": null, "start_secs": 960.0 }
```

```json
{ "type": "device_state", "device_id": "living-room", "device_name": "Living Room", "screen": "player",
  "now_playing": { "media_id": "movie:693134", "title": "Dune: Part Two", "subtitle": null,
    "position_secs": 1284.5, "duration_secs": 9960.0, "paused": false, "stream_badge": "4K HDR10",
    "playback_id": "…" } }
```

### Brain to client

A TV receives the frames targeted at it exactly as above, plus these. `viewer_id` is set unless the change
belongs to Everyone, so a phone can ignore changes for a viewer it isn't showing. TVs get only their current
viewer's. Guest night sends none.

```ts
{ type: "device_list", devices: ConnectedDeviceSummary[] }
{ type: "device_registered", device_id: string, room_rev: number }
{ type: "watch_progress", progress: WatchProgress, viewer_id?: string }
{
  type: "watched_changed", media_id: string, kind: "movie" | "series" | "anime",
  scope: "title" | "episode" | "season", watched: boolean, work_id: number | null, season: number | null,
  episode: number | null, updated: number, viewer_id?: string
}
{ type: "history_removed", media_id: string, viewer_id?: string }
{ type: "saved_changed", media_id: string, canonical_key: string, saved: boolean, viewer_id?: string }
{ type: "radar_changed", viewer_id: string }
{ type: "profiles_changed" }
{ type: "playback_prefs", viewer_id?: string } & PlaybackPrefs
{ type: "household_prefs", lights_out_mins: number | null, rev: number }
{ type: "wrestling_prefs", enabled: boolean, rev: number }
{ type: "reception_prefs", reviews_enabled: boolean, rev: number }
{
  type: "playhead_moved", media_id: string, season?: number, episode?: number, position_secs: number,
  owner_name: string, playback_id: string, epoch?: number, owner_device?: string, prev_playback_id?: string,
  viewer_id?: string
}
{ type: "playback_failed", device_id: string, code: string }
{ type: "brain_connectivity", wan_online: boolean }
```

| Frame | Sent to | What to do |
| --- | --- | --- |
| `device_list` | Everyone, on any change to a device | Replace your list. |
| `device_registered` | Only the socket whose `register_device` succeeded | Trust your own `device_list` row from this `room_rev` on. A lower one predates your registration. |
| `watch_progress` | TVs showing that viewer; phones too after a manual watched mark | Update progress in place. |
| `watched_changed` | TVs showing that viewer, and phones | Refresh episode lists and Up Next. |
| `history_removed` | TVs showing that viewer | Remove the title from Continue Watching. |
| `saved_changed` | TVs showing that viewer, and phones | Update the Saved badge. |
| `radar_changed` | TVs showing that viewer, and phones | Fetch `GET /api/v1/radar`. |
| `profiles_changed` | Everyone | Fetch `GET /api/v1/profiles` and drop prepared automatic choices. |
| `playback_prefs` | TVs showing that viewer, and phones | Apply it if `rev` is newer. |
| `household_prefs`, `wrestling_prefs`, `reception_prefs` | Everyone | Apply it if `rev` is newer. |
| `playhead_moved` | Everyone, or only the TVs involved for a named viewer | If you are playing under `prev_playback_id`, pause. |
| `playback_failed` | Phones | Show the reason. Only `TORBOX_MONTHLY_LIMIT` is sent. |
| `brain_connectivity` | Registered TVs | Use it to explain a stalled online stream. Don't interrupt playback. |

```json
{ "type": "playhead_moved", "media_id": "movie:693134", "position_secs": 1284.5, "owner_name": "Phone",
  "playback_id": "…", "epoch": 7, "prev_playback_id": "…", "viewer_id": "household" }
```

## Framed watch stream

`POST /api/v1/watch` and a `catch` commit can return the session and the video in one response, which saves a
round trip before the first frame. Ask for it with:

```http
Accept: application/vnd.velvet.watch-stream
```

| Bytes | Content |
| --- | --- |
| 4 | Length of the JSON, as an unsigned big-endian integer |
| 4 | ASCII `vlvt` |
| *length* | The JSON the endpoint normally returns (`WatchSession` or `CommitResponse`) |
| rest | Fragmented MP4: `ftyp` and `moov`, then `moof` and `mdat` pairs until the end of the title |

This applies only when the session uses the `remux` lane and the browser plays through Media Source Extensions.
Otherwise the reply is ordinary JSON, so check `Content-Type`.

## Shared types

The types most clients need first. `openapi.yaml` describes every field and has all the others.

```ts
type Audience = { profile_id?: string, kind?: "everyone" | "viewer" | "guest", name?: string }
type CommitResponse = {
  plan_id: string, command_id: string, state: "confirmed" | "sent_unconfirmed" | "stale",
  watch?: WatchSession, replayed?: boolean
}
type ConnectedDeviceSummary = {
  device_id: string, name: string, model: string, online: boolean, now_playing?: NowPlayingState | null,
  screen?: string, telemetry?: DeviceTelemetry, profile?: DeviceProfile,
  dolby_vision_override?: boolean | null, room_rev?: number, audience?: Audience
}
type DeviceProfile = {
  device_id: string, name: string, model: string, max_width: number, max_height: number,
  supports_hevc: boolean, supports_av1: boolean, supports_dolby_vision: boolean, supports_dv_fel?: boolean,
  supports_hdr10: boolean, audio_output: "optical_spdif" | "hdmi_earc" | "stereo_pcm",
  max_bitrate_mbps: number, has_hi10p_hw?: boolean, supports_ordered_chapters?: boolean,
  device_class?: "tv" | "browser", audio_decode?: string[], hdr_display?: boolean, containers?: string[]
}
type DeviceTelemetry = {
  video_codec?: string | null, audio_codec?: string | null, audio_output?: string | null,
  width?: number | null, height?: number | null, dropped_frames?: number, last_error?: string | null,
  updated_at?: string | null, buffer?: PlaybackBuffer
}
type ExternalIds = { tmdb?: number | null, imdb?: string | null, trakt?: number | null }
type ExternalSubtitle = {
  id: string, provider: string, language: string, language_name: string, label: string, format: string,
  mime_type: string, url: string, hearing_impaired: boolean, forced: boolean, hash_match?: boolean,
  sync_id?: string
}
type FeedPageResponse = {
  feed: string, title: string, section: string, page: number, has_more: boolean,
  total_results?: number, items: MediaItem[]
}
type MediaItem = {
  id: string, ids: ExternalIds, kind: "movie" | "series" | "anime", title: string, year: number | null,
  premiered: string | null, overview: string, rating: number | null, rating_source?: "anilist" | "tmdb",
  mdblist_score: number | null, runtime_mins: number | null, certification: string | null,
  director: string | null, genres: string[], poster_path: string | null, landscape_path: string | null,
  backdrop_path: string | null, clearlogo_path: string | null, trailer_youtube_key: string | null,
  original_language?: string, palette: AdaptivePalette, progress: WatchProgress | null, up_next?: UpNextRef,
  work_id?: number, airing?: AnimeAiringInfo, poster_has_title?: boolean, backdrop_is_composed?: boolean,
  connections?: WorkConnection[], run?: SeriesRun, print_ready?: string, saved?: boolean, watched?: boolean,
  // A copy is available to this viewer. `false` on a Library card means its server can't be reached.
  owned?: boolean,
  // The series or anime franchise has finished or been cancelled.
  ended?: boolean
}
type NowPlayingState = {
  media_id: string, title: string, subtitle?: string | null, position_secs: number, duration_secs: number,
  paused: boolean, stream_badge: string, playback_id?: string, next_episode?: string,
  skip_offer?: SkipOffer, audio_track?: string, subtitle_track?: string, season?: number, episode?: number
}
type ParsedRelease = {
  resolution: number, codec: string, bit_depth?: number, hdr: string, dv_profile?: DolbyVisionProfile,
  audio: string, channels: string, is_remux: boolean, is_webdl: boolean, is_cam: boolean
}
type PlanMedia = {
  media_id: string, season?: number, episode?: number, stream_id?: string,
  kind?: "movie" | "series" | "anime", title?: string, year?: number, ids?: ExternalIds, work_id?: number,
  unit?: number, audio_mode?: string
}
type PlanResponse = {
  plan_id: string, expires_at: string, intent: "catch" | "throw" | "play" | "stop", risk: "low" | "medium",
  effects: string[], preconditions: PlanPreconditions, preview: PlanPreview
}
type PlaybackPrefs = {
  subtitle_default: "on" | "forced_only" | "off",
  subtitle_lang: "device_default" | "en" | "ja" | "es" | "fr", subtitle_translate_foreign: boolean,
  subtitle_style: "minimal" | "glass" | "cinema" | "high_contrast",
  subtitle_opacity: "subtle" | "default" | "solid", subtitle_color: "white" | "ivory" | "gold",
  subtitle_size: "small" | "default" | "large", subtitle_position: "low" | "default" | "raised",
  subtitle_stream_styling: "velvet" | "as_authored", subtitle_speaker_sfx: boolean,
  audio_lang: "original" | "device_default" | "en" | "ja" | "es" | "fr", volume_leveling: boolean,
  seek_step_secs: 10 | 15 | 30, auto_play_next: boolean,
  skip_segments: "ask" | "auto_intros" | "auto_all" | "off", chapters: boolean,
  blur_unwatched_episodes: boolean, rev: number
}
type Profile = {
  id: string, name: string, avatar: "initials" | "star" | "moon" | "sun" | "leaf",
  color: "oxblood" | "bottle" | "ochre" | "rust" | "teal",
  source_matching: "exact" | "balanced" | "flexible", audio_mode: "original" | "sub" | "dub" | "dual",
  audio_language: string | null, subtitle_language: string | null, is_kids?: boolean,
  max_maturity?: "g" | "tv_y7" | "pg" | "pg_13" | "r",
  unrated_policy?: "allow" | "allow_in_allowed_libraries" | "block", source_policy?: SourcePolicy,
  pin_required?: boolean, pin_length?: number, policy_rev?: number
}
type Profiles = {
  profiles: Profile[], active_id: string, default_id: string, room_rev?: number,
  parental_pin_configured: boolean, parental_pin_length?: number, active_restricted: boolean,
  viewer_token?: string
}
type ScreenCaps = {
  device_class?: "tv" | "browser", form?: "phone" | "tablet" | "desktop" | "unknown", native_hls?: boolean,
  mse?: boolean, prefer_native_hls?: boolean, apple?: boolean, hevc?: boolean, hevc_10?: boolean,
  av1?: boolean, av1_10?: boolean, hdr_display?: boolean, audio_decode?: string[], containers?: string[],
  max_height?: number
}
type StreamCandidate = {
  id: string, provider: string, debrid_provider?: string | null, raw_title: string,
  filename?: string | null, info_hash?: string | null, file_idx?: number | null, direct_url?: string | null,
  size_bytes: number, seeders: number, cached: boolean, parsed: ParsedRelease, score: number,
  optical_badge: "optical_native" | "optical_downmix" | "optical_heavy" | "unknown", veto?: number,
  why?: number, provenance?: string, veto_line?: string, release_group?: string, print?: string
}
type StreamPlayResponse = {
  direct_url: string, lan_stream_url?: string, filename: string | null, size_bytes: number | null,
  headers: [string, string][], playback_id: string,
  stream_route: "local" | "brain_online" | "direct_online" | "unknown", lease_id?: string | null,
  pin_playback_id?: string, pin_hit?: PinHit
}
type StreamResolveRequest = {
  media_id: string, ids: ExternalIds, kind: "movie" | "series" | "anime", title: string,
  year?: number | null, season?: number | null, episode?: number | null, device_id?: string | null,
  preferred_audio_lang?: string, preferred_subtitle_lang?: string, original_language?: string,
  work_id?: number, unit?: number, audio_mode?: string, screen?: ScreenCaps
}
type StreamResolveResponse = {
  resolve_status?: "degraded" | "brain_offline",
  degraded_providers?: {provider: string, reason: string, retry_after_secs?: number}[],
  audio_mode?: string, preferred_audio_lang?: string, preferred_subtitle_lang?: string,
  season_plan?: SeasonPlan, elapsed_ms: number, auto_play: StreamCandidate | null,
  auto_fallback_indices?: number[], candidates: StreamCandidate[], episode_parts?: EpisodeParts[],
  resume_part?: {candidate_id: string, start_secs: number, bookmark_secs: number},
  resume_from_start?: boolean, original_language?: string
}
type EpisodeParts = {
  total: number, parts: {candidate_id: string, part: number, title?: string}[]
}
type WatchProgress = {
  media_id: string, kind: "movie" | "series" | "anime", title: string, season?: number | null,
  episode?: number | null, position_secs: number, duration_secs?: number | null, percent: number,
  watched: boolean, last_played: string
}
type WatchSession = {
  sid: string, playback_id: string, lane: "direct" | "remux" | "sibling" | "handoff" | "unavailable",
  handoff_reason?: "ffmpeg_missing" | "incompatible_media" | "hdr_on_sdr" | "browser_unsupported" | "unknown",
  url?: string, stream_url?: string, playlist?: string, mime?: string, start_secs: number,
  duration_secs?: number, title: string, subtitle?: string, artwork?: string, truth: string,
  subtitles?: WatchSubtitle[], auto_subtitle: number | null, audio_tracks?: WatchAudioTrack[],
  audio_index?: number, preferred_subtitle_lang?: string, night_mix_available?: boolean,
  night_mix?: boolean, from_device?: string, from_name?: string, audience: Audience, media_id: string,
  season?: number, episode?: number, idle_secs: number, offset_secs?: number
}
type WatchSubtitle = {
  id: number, label: string, lang?: string, vtt_url: string, playlist_url: string, forced?: boolean,
  origin?: "embedded" | "online" | "local" | "unknown",
  role?: "full" | "signs" | "forced" | "sdh" | "unknown", detail?: string, progressive?: boolean,
  sync_id?: string, track_idx?: number
}
```

## Keeping this reference honest

`python3 scripts/check-contracts.py` reads the router in
[`http.rs`](../crates/velvet-brain/src/http.rs) and every router it merges, then compares each method and path
with `openapi.yaml` and with the endpoint headings on this page. A route added, removed or renamed in only one of
the three fails CI. It follows only the router that `create_router` returns, and it stops with an error on router
code it can't read. OpenAPI has no syntax for a path parameter that spans several segments, so `openapi.yaml` marks
axum's `{*name}` with `x-velvet-wildcard-path: true`. The check doesn't compare fields, so update schemas along with
the types they describe.
