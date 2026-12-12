# AIOStreams support

**Status:** plan. Package 1 is being built; nothing here has shipped. Revised 2026-12-11 after six independent reviews, against AIOStreams 2.39.0 (`0e65c2f`) and Velvet master `1e297d7`.

Nothing in this plan has been tested against a running AIOStreams, a Usenet provider or a TorBox account. The AIOStreams facts come from reading its source. The live check at the end is what turns this into a claim.

## Summary

AIOStreams is a Stremio addon, and Velvet already scrapes it. What Velvet can't do is play a stream that AIOStreams serves from its own server. That rules out its Usenet engine and anything behind its built-in proxy.

This plan has the brain relay those streams to the TV, to Watch Here and to handoff. The addon's URL and every link it resolves to stay on the brain.

**What Velvet can say afterwards:** "Plays streams from AIOStreams, including ones its own Usenet engine serves. Velvet never searches indexers, reads NZBs, or connects to a Usenet provider." The "Not a media-acquisition suite" line in [VISION.md](VISION.md) still holds. The claim is made only after the live check passes, and names the AIOStreams version it was tested on.

## What happens today

When you press play on a link-only addon stream, the brain follows the link and looks at where it ends up (`resolve_playback` in `crates/velvet-plugins/src/addons.rs`).

| Where the link ends up | Today | After this plan |
| :--- | :--- | :--- |
| A debrid CDN (public https, another host) | Plays directly | No change |
| Video served by AIOStreams from the address Velvet was given | Refused, then the whole addon is disabled | **Relayed by the brain** |
| The same video, but on a different address than Velvet was given | Could be handed to the TV | Refused, with the fix in the message |
| An AIOStreams error clip ("downloading", "rate limited") | Refused, then the whole addon is disabled | Clear error, addon keeps working |
| TorBox's CDN | Refused: `token=` looks like a leaked key | Plays directly, once one real link confirms the rule (section 10) |
| A torrent streamed by AIOStreams' own engine | Refused, then the whole addon is disabled | Refused by default (section 9) |
| A URL with a login in it (NzbDAV, AltMount, Easynews) | Dropped when scraped | Still dropped; setup says why |
| No URL, only `nzbUrl` (AIOStreams' "NNTP" service) | Dropped silently | Still dropped; setup says why |

### Bugs this fixes for people who never use Usenet

1. **One failed play disables AIOStreams.** AIOStreams reports a failure by redirecting to a short clip such as `/static/downloading.mp4`. Velvet follows it, sees a video, decides the addon "streams through its own proxy", and drops all of that addon's links until its URL changes or the brain restarts. Reproduced against a local server that redirects the same way.
2. **webOS shows nothing when a play fails.** The webOS app discards the brain's error text, and a failed fallback can leave a black screen.
3. **A playback error can put a media capability in the Android log.** `onPlayerError` logs the raw exception, which carries the stream URL.

## Goals

1. Press play on an AIOStreams Usenet result and it plays, with working seek and resume, on Android TV, Fire TV and webOS.
2. The same stream works in Watch Here and in TV-to-phone handoff.
3. The addon's URL, its keys, and every link the brain relays never reach a client, a log or an error message.
4. A failed stream says what went wrong, and other streams keep working.
5. One bad pick cannot spend a pile of indexer downloads or debrid additions.
6. Debrid links keep going straight to the CDN.

**Not goals:** indexer search, NZB handling or NNTP in Velvet; installing or managing AIOStreams; playing URLs that contain a login; per-stream `proxyHeaders`; relaying third-party hosts for an addon; live TV and HLS playlists through addons.

## Decisions

These were open or disputed in review. Each is settled here so the build does not reopen them.

| Question | Decision | Why |
| :--- | :--- | :--- |
| Relay, or hand the TV the addon's stream link? | Relay | The link is a key to the owner's Usenet account and never expires. The TV also can't reach a Docker service name, and a direct link does nothing away from home or in Watch Here. |
| Which streams may be relayed? | Only those on the exact origin (scheme, host, port) the addon was configured with | Otherwise a hostile addon could make the brain fetch any public file from the user's home address. |
| AIOStreams' links live on a different address than Velvet was given (`BASE_URL` differs) | Refuse with `ADDON_BASE_URL_MISMATCH` and tell the user to add the addon under the same address AIOStreams uses | Relaying another host breaks the rule above. Changing `BASE_URL` would break the user's other Stremio apps. |
| Reuse the adapter media tickets? | No. Addon relays get their own grant type | Adapter tickets carry a plain hash of their revision string. Tied to an addon URL, that hash would let anyone holding a grant test guesses of the secret URL offline. |
| Cache failures? | Yes, briefly, plus a small budget per addon and title (section 2) | Older TV apps retry blindly. The brain is the only place that can protect them. |
| Follow a redirect during a seek? | Never | A redirect mid-stream is either an error clip or an attack. |
| Resume a stream when the upstream drops mid-body? | Not in the first release. Decide after the live check | Re-opening against the same pinned file is safe, but nobody has measured whether drops happen. |
| A `200` that ignored `Range` | Refuse as not seekable | Seek and resume are goal 1. AIOStreams' own check accepts these; this is a deliberate difference. |
| TV apps need no change? | False. They need the changes in section 6 | The first draft of this plan claimed otherwise. |

## Design

### 1. Classify the playback link

Replace the automatic same-origin redirect following with a manual loop: one request, then at most three follows. Each request is a `GET` with `Range: bytes=0-0` and `Accept-Encoding: identity`. The HTTP client follows nothing by itself, and the body is never read. AIOStreams answers `HEAD` with 405 on its playback route.

This needs a new `HttpTransport` method that neither follows redirects nor reads the body. `send_headers_only` follows same-origin redirects, and `send_no_redirect` reads the body.

**One deadline.** The whole resolve, including the wait for a resolve slot, shares one 40 s deadline. Today the slot wait and the request each get their own timer. When the deadline passes on an addon that was asked, the answer is `ADDON_NOT_READY`: AIOStreams is probably still working, and a second press joins its running attempt. A play that never got a resolve slot answers `ADDON_PLAYBACK_BUSY`: the addon was never asked, so nothing is remembered or counted.

**Rules, in order, for each response:**

*A redirect* (301, 302, 303, 307 or 308 only). There must be exactly one `Location`, at most 4096 bytes as sent, with no control characters, joined against the URL that returned it. A target with a login, port 0, a scheme other than http or https, or an IPv4 address written as IPv6 (`[::ffff:a.b.c.d]`) is `UnsafeTarget`. Then:

| Target | Result |
| :--- | :--- |
| Same origin, and the path is exactly `/static/<name>.mp4` | `Refused(reason)` from the clip table below. The clip is not fetched. |
| Same origin, anything else | Follow it. With no follows left: `NoRedirect`. |
| Same host as the link or the addon, on another scheme or port | `NoRedirect` |
| Another host, with an AIOStreams self-served path (`/api/v1/engine/stream/`, `/api/v1/usenet/stream/`, `/api/v1/proxy/`, `/static/<name>.mp4`) | `BaseUrlMismatch`. Never handed out. |
| Another host that is public https and passes the secret checks | `Direct`: hand out the URL, as now. It is not fetched. |
| Another host that fails those checks | `UnsafeTarget` or `LeaksSecret`, as now |

AIOStreams' paths are matched the way its router reads them: without regard to case, and percent-decoded. The secret checks cover a target's host name as well as its path and query, and ignore letter case for any secret of ten characters or more, because a URL parser lower-cases the host.

*A `206`.* It must have identity encoding, one valid `Content-Range: bytes 0-0/N` with N above zero, and a type that is not a playlist, HTML, JSON or text. Then:

| Condition | Result |
| :--- | :--- |
| N under 1 MiB | `Refused(Failed)`: an error clip or a stub. AIOStreams' clips are 15–31 KB. |
| N under 8 MiB when the stream advertised 100 MiB or more | `Refused(Failed)` |
| The URL is not on the addon's configured origin | `BaseUrlMismatch` for an AIOStreams path, otherwise `Unsupported` |
| Otherwise | Self-served. Until package 5 ships: `Unsupported` ("Velvet can't play this addon's own streams yet"). After: `Relay`. |

*A `200`.* A body under 1 MiB, or a type other than `video/*` or a generic download type, is `Refused(Failed)`. Anything else is `Unsupported` (not seekable). Comet serves its error clip this way, so the size check must cover `200` as well as `206`.

*Any other status.* 429 is `Refused(RateLimited)`. 401 and 403 are `Refused(Account)`. The rest are `Addon(Status)`, as now.

**Clip table.** The name picks the message. It never decides whether something is a video.

| Clip name | Reason |
| :--- | :--- |
| `downloading` | `NotReady` |
| `429`, `store_limit_exceeded`, `content_proxy_limit_reached` | `RateLimited` |
| `401`, `403`, `payment_required` | `Account` |
| `download_failed`, `no_matching_file`, `unavailable_for_legal_reasons` | `SourceGone` |
| `200` | `NotAVideo`: AIOStreams lists actions such as "refresh library" as streams |
| `500`, anything else | `Failed` |

**Delete `proxy_addons` and `PlaybackError::ProxyOnly`.** Nothing disables a whole addon any more. `ProxyOnly` never reached the wire, so no client depends on it.

**Tighten the link rules while here.** These are existing gaps the relay would make worse:

- `link_scope` compares host and port but not scheme, so an https addon on a private address can emit an http link on the same host and port. Require the same scheme.
- `private_scope_ip_allowed` lets through IPv4-translated addresses (`::ffff:0:0/96`), `fec0::/10` and `100::/64`. Block them.
- Reject port 0, and strip at most one trailing dot from a host.

### 2. Failures and what they cost

One press on a dead Usenet release can cost several indexer downloads: AIOStreams tries up to three releases by default, the TV then tries up to four more sources, and each of those does the same. A debrid link that isn't cached adds a torrent to the user's account each time. The brain limits this, because older TV apps cannot.

- **Share one attempt.** Concurrent plays of one ticket share a single resolve, including its failure.
- **Remember a failure briefly, per ticket.** 30 s for `NotReady`, 60 s for `SourceGone` and `Failed`, 120 s for `Account` and `RateLimited`. `Unsupported` and `BaseUrlMismatch` last as long as the ticket, since the answer cannot change.
- **Cool down a rate-limited addon.** After `RateLimited`, that addon's unresolved tickets answer locally for 30 s, or for the upstream `Retry-After` clamped to 10–300 s.
- **Budget per addon and title.** After two refused or timed-out resolves for one title from one addon within five minutes, further resolves for that pair answer `ADDON_RETRY_PAUSED` until the window passes. Tickets need to record which title they were scraped for.
- **A stream that resolves and then won't start counts too.** A source can pass the classifier and then have its first real range refused or left unanswered. The player fails, moves to the next source, and the same happens again: every resolve "succeeded", and each cost what a resolve costs. So the first time the addon's server refuses a viewer's range, or doesn't answer it in time, on a relay no viewer has had a byte of, that counts against the title like a failed resolve. Once per relay: not for each of several ranges asked together, not on a retry, and not again for a failure that a refresh or the relay's end already counted. A 429 on that range also starts the addon's cool-down. What the brain decides by itself (no slot, a cancelled request, an expired grant), a client that went away and a plain network error don't count. Neither does anything after a viewer has had a byte: that is a seek that failed.

Network errors and expired tickets do not count against the budget. Neither does an answer the brain gave by itself from a cool-down or a spent budget. A play that waited for a resolve slot checks both limits again when it gets one, and a failed play is recorded before its slot is freed, so a queue of plays cannot run past a limit. The numbers are starting points; the live check tunes them.

A ticket belongs to one title. A link an addon lists under two titles gets two tickets, so a failure is charged to the title it was listed for. A ticket that expires and is listed again starts over.

**Error codes.** Messages are fixed text, as now. No URL, clip name or upstream body appears in one.

| Code | Status | Message |
| :--- | :--- | :--- |
| `ADDON_NOT_READY` | 409 | The addon is still fetching this. Try again in a minute, or pick another source. |
| `ADDON_RATE_LIMITED` | 429 | The addon or its provider hit a limit. |
| `ADDON_RETRY_PAUSED` | 429 | This addon just failed twice for this title. Velvet paused retries for a few minutes. |
| `ADDON_ACCOUNT` | 502 | The addon's account was rejected. Check the addon's settings. |
| `ADDON_SOURCE_GONE` | 502 | This source is missing or incomplete. Pick another. |
| `ADDON_STREAM_UNSUPPORTED` | 502 | One of: Velvet can't play this addon's own streams yet; this stream can't seek; that entry isn't a video. |
| `ADDON_BASE_URL_MISMATCH` | 502 | This addon serves video from a different address than the one Velvet was given. Add it to Velvet under the address AIOStreams itself uses. |
| `ADDON_P2P_REFUSED` | 409 | This stream would download a torrent on the addon's own connection. Velvet doesn't play those unless you allow it. |
| `ADDON_PLAYBACK_FAILED` | 502 | The addon couldn't play this. (Exists today.) |
| `PLAYBACK_EXPIRED`, `ADDON_PLAYBACK_BUSY` | 410, 503 | Unchanged |

`ADDON_NOT_READY` is 409 and not 503 because Watch Here's source loop treats 503 as "the brain is overloaded, stop".

**What a failure does to the next source.** The same policy applies in the TV apps and in Watch Here's source loop:

| Code | Other sources from the same addon | Sources from other addons |
| :--- | :--- | :--- |
| `ADDON_RATE_LIMITED`, `ADDON_RETRY_PAUSED`, `ADDON_ACCOUNT`, `ADDON_BASE_URL_MISMATCH`, `PLAYBACK_EXPIRED` | Skip all | Continue |
| `ADDON_NOT_READY`, `ADDON_SOURCE_GONE`, `ADDON_STREAM_UNSUPPORTED`, `ADDON_P2P_REFUSED`, `ADDON_PLAYBACK_FAILED` | Try at most one more | Continue |
| `ADDON_PLAYBACK_BUSY` | Stop | Stop |

An expired link costs nothing to skip, and that addon's other links are as old. A source the user picked by hand never falls through to another. It reports its own error.

Watch Here's loop in `watch/routes.rs` currently stops on any 503 or 410 and continues on everything else, which gets `RateLimited` and `Account` backwards. It should decide from a typed outcome, not from the HTTP status.

### 3. The relay, inside the plugin host

Everything that knows a URL stays in `velvet-plugins`. The brain gets handles with no URL in them.

**Streaming transport.** `HttpTransport` can only buffer a whole response or read headers. Add a method that opens a response and hands back its head and an unread body stream: no redirects, no proxy, no cookies, no Referer, no gzip, DNS answers still filtered by scope. The buffered methods keep serving manifests, searches and subtitles unchanged.

**Types.** Fields are private; none of these can print a URL.

```rust
pub enum AddonPlayback {
    Direct(ResolvedPlayback),
    Relay(AddonRelay),
}

#[derive(Clone)]
pub struct AddonRelay {
    id: RelayId,            // random 128 bits, not the candidate ticket
    addon_id: String,
    incarnation: u64,       // changes when the addon is removed, re-added or re-scoped
    size: NonZeroU64,       // from the first Content-Range, exact
    filename: Option<String>,
    kind: SelfServedKind,   // Usenet, Torrent, Proxy or Unknown
}

pub struct RelaySpan { first: u64, last: u64 }      // inclusive, checked
pub struct OpenedRelay { pub span: RelaySpan, pub total: u64, pub body: RelayBody }
pub struct RelayBody { /* a stream of Bytes with fixed-text errors */ }
pub struct RelayHold { /* a play's hold on a relay; dropping it gives it back */ }

impl PluginHost {
    pub async fn resolve_playback(&self, stream_id: &str) -> Result<AddonPlayback, PlaybackError>;
    pub fn relay_is_live(&self, relay: &AddonRelay) -> bool;
    pub fn relay_ended(&self, relay: &AddonRelay) -> Option<PlaybackError>;
    pub fn lookup_relay(&self, id: &RelayId) -> Option<AddonRelay>;
    pub async fn open_relay(&self, relay: &AddonRelay, span: RelaySpan, deadline: Instant)
        -> Result<OpenedRelay, PlaybackError>;      // a viewer's range
    pub async fn probe_relay(&self, relay: &AddonRelay, span: RelaySpan, deadline: Instant)
        -> Result<OpenedRelay, PlaybackError>;      // a look at the file
}
```

As built, `AddonPlayback::Relay` carries the `AddonRelay` and the `RelayHold` of the press that was answered with it.

`ResolvedPlayback` derives `Debug` with its URL today. Give it a hand-written one that prints the host only.

**Two lifetimes, kept apart.** A candidate ticket is "a link you could pick". It lives six hours from the last search and a busy search can evict it. An active relay is "a file someone is playing". It lives in its own bounded registry, keyed by its own random id, for six hours from the press of play. A new play of the same candidate ten minutes later creates a new relay and leaves the first viewer's file alone.

**A relay lasts while somebody plays it, and ten minutes.** A press of play that is answered with a relay takes a hold on it, in the step that hands it out. While a play holds it, a relay lives six hours from its last press. When the last hold is given back, the relay isn't retired at once: it stays for the rest of the ten minutes in which its ticket is answered from memory, so stopping and pressing play again asks the addon nothing. A relay nobody holds once those ten minutes are over is retired. Taking a hold and giving one back are each one step under the registry's lock, so a press is never answered with a relay that a viewer who just stopped is taking away.

**A look is not a play.** The brain sometimes reads a few kilobytes to tell what a file is. That goes through `probe_relay`: it never asks the playback link for a new target, its failure counts against nobody, and it doesn't make the relay look watched.

**Addon incarnation.** Each configured addon gets a number that changes when it is removed, re-added, given a new URL, or has its private-network setting changed. Tickets and relays carry it. Removing an addon and re-adding the same URL must not bring an old stream back to life, which the current URL comparison allows. Streams in progress stop when it changes.

**Seeks go to the resolved link, never back through the playback link.** The playback link can cost an indexer download each time. This holds when the playback link redirects somewhere else, which is what AIOStreams' paid route does. When a link serves video itself with no redirect, every seek has to go to that same link. That is fine for AIOStreams' proxy links. An AIOStreams playback-route link that answers with video directly is refused.

**Opening a range.** Accept only a `206` for exactly the span asked, with the pinned total and identity encoding. A redirect to a known error clip fails with that reason; any other redirect fails. Nothing is followed.

**Refresh.** A 401, 403, 404 or 410 on a range triggers one refresh through the playback link, shared by every request waiting on that relay. It happens at most once per ten minutes and twice per relay. The new link must be on the addon's own origin, with the same total, and the same strong `ETag` when both sides send one. If the identity cannot be shown to match, the relay fails with `SourceChanged` and the player moves on; two different files are never joined. Nothing is retried after a byte has been sent.

**DNS.** For an addon on a private address configured by name, remember the address that answered the resolve and use it for that relay's range requests.

### 4. Serving it from the brain

`GET` and `HEAD /api/v1/addons/media/{relay_id}?t=<grant>`, mounted beside the adapter media routes: outside bearer auth, CORS and compression; inside the trusted-host check and the private-response headers.

- **Grant.** A new `AddonMediaTickets` type with its own per-boot key and domain string. It signs the relay id, incarnation, expiry and a nonce. (Not the addon id: the relay id is random and never reused, and signing only what the request itself carries lets the signature be checked before anything is looked up.) No URL and no hash of one goes in. Exactly one `t` parameter is accepted and nothing else. Any miss, forgery, expiry or dead addon gets the same 404.
- **Plays.** The set of plays going on is what says whether a grant opens anything: a grant is good only while the play it was minted for is in the set, as well as being signed, unexpired and for a live relay. There is no list of released grants. A play enters the set, with its hold on the relay, before the file is looked at, and leaves it with the hold on any error, cancellation, release or expiry. The set holds 1,024 plays and one device may have 64 of them; past either, a new play is refused with `ADDON_PLAYBACK_BUSY` and nothing that is playing is evicted.
- **Logs and headers.** Add `/api/v1/addons` to `is_private_route`, and mask the id in the request span the way `/api/v1/streams/lan/` is masked.
- **`HEAD`** is answered from the pinned size with no upstream request. It describes the whole file whatever `Range` comes with it.
- **Ranges.** An unsatisfiable range gets 416 with `bytes */N` locally. A `GET` with no `Range` opens the full span upstream and answers 200 with an exact `Content-Length`.
- **Headers.** The brain writes every response header itself: type from an allowlist, length, range, `Accept-Ranges`, `no-store`, `nosniff`, `no-referrer` and the sandbox policy. Nothing from upstream is copied. Upstream gets only the method, a brain-written `Range`, `Accept-Encoding: identity` and Velvet's own User-Agent.
- **Type.** When the stream has no usable file name, read the first few kilobytes at resolve time and identify the container from them. webOS needs a real video type. One look per relay runs at a time and everyone who presses play meanwhile shares its answer; what it read is remembered, and that it read nothing is remembered for a minute. A look that finds the relay over (another file, an addon that was removed) fails the play with that reason. One that just couldn't read the bytes leaves the type generic. WebM is told from Matroska by the `DocType` in its header.
- **One deadline for a play.** The resolve and the look together are answered within 42 s, inside Android's 45 s. A resolve that used most of that leaves the look what is left, and with under a second left no look is started.
- **Limits.** One limiter for the whole brain, shared with adapters: 32 streams in total, 8 per source, with addons and adapters keyed apart. Addons share 24 of the 32 between them, so adapters always have eight. Add 4 per relay, and a small separate pool for probes so a subtitle or container probe can't starve playback.
- **Stalls.** The 30 s idle timer only watches the upstream. A client that stops reading holds its slot for hours today. Add a 120 s downstream stall timeout; a paused player reconnects with a `Range` request.
- **Header wait.** One 20 s deadline for the response head, including any refresh. Android's player gives up at 30 s.
- **Endings.** Streams stop when the addon's incarnation changes, when the brain shuts down, when the play's grant expires, and when the play is released: by `/streams/release`, by a progress report with `playback_stopped`, or by a failed playback outcome. Each of these reaches a stream wherever it is waiting, including a sender blocked on a client that isn't reading. Releasing a play gives back its hold on the relay; the relay itself follows the rule in section 3.

`/streams/play` returns this URL as `direct_url`, with `headers: []` and the exact size, the same shape as a Jellyfin or WebDAV play. There is no `lan_stream_url`: the brain is already in the path.

Every answer under the media path carries the sandbox policy, including the ones given before the route is reached: an untrusted `Host`, a method with no handler, a path beside the route.

When an addon's incarnation changes, the brain also drops the ranked results it remembers for titles: they list tickets that can only answer "expired".

The relay loop itself is shared with adapters. Extract it from `relay_adapter_media` first, with adapters as the only caller and no change in their behaviour, then add the addon source.

### 5. Watch Here and handoff

Add `SourceOrigin::Addon`. About 18 places branch on the source type with paired `local()` and `adapter()` checks, and a third kind of source falls silently into the "plain URL" branch. Do this in two steps:

1. **Refactor first.** Replace the paired checks with exhaustive matches, and make "has a URL" something only the HTTP variant can answer. No behaviour changes. The compiler then finds every site.
2. **Add the variant.**

| Place | Addon behaviour |
| :--- | :--- |
| `watch.rs`, direct lane | Always the session's `/file` URL. Only an HTTP source may emit an outside URL. |
| `watch.rs`, `upstream_allowed` | The relay is live |
| `watch/proxy.rs`, `relay` | The shared relay loop over `open_relay` |
| Browser file route and the FFmpeg loopback | Both go through that dispatch |
| `plans.rs`, `probe_source`; embedded subtitle windows | A bounded range reader over `open_relay`, with the same byte, range and time caps the adapter probe has |
| `watch/direct_subs.rs`, `playhead.rs`, subtitle routes | Ordinary external subtitle search. No sidecars, no URL-based sync. |
| `http.rs`, both play paths | Build the origin from `AddonPlayback::Relay`. No hash, no debrid reservation, no LAN ignition. |

The existing probe takes a URL and headers. Extract the sparse parser from `adapters/byte_truth.rs` behind a small range-reading trait, so adapters and addons share it.

**Slower sources need longer waits.** For addon sources only: container probe 10 s (4 s today), FFmpeg `-rw_timeout` 25 s (10 s), start-up deadline 30 s (15 s). The web remote's plan and commit timeouts rise to 20 s and 35 s. The live check confirms these.

**One resolve per tap.** Watch Here's source loop moves to the next candidate when a probe times out. For an addon source that already resolved, keep it and plan with what is known.

If package 5 ships before package 6, Watch Here answers `WATCH_HERE_UNSUPPORTED_SOURCE` for a relayed stream. It must never record one as a plain URL.

### 6. TV apps

Older apps keep working: they treat a relayed stream like any brain URL and treat new error codes as a generic failure. The brain's limits in section 2 protect them. These changes make failures legible and stop the apps working against those limits.

**Android**

- Stop logging the raw `PlaybackException`. Log the error code name and the sanitized description. Add `t`, `c` and `sync` to the parameters `PlaybackErrors` redacts.
- Apply the fallback policy from section 2, keyed on the candidate's provider. Show the brain's message and hint when the queue runs out.
- Later, with package 5: treat `/api/v1/addons/media/` as a brain media URL for chapter probing and MKV fast start.

**webOS**

- Read `code`, `error` and `hint` from a failed brain response.
- Give the play request a 50 s timeout. It has none.
- When the fallback queue runs out, stop the player and show the error. Today it shows nothing and can leave a black screen.
- Apply the same fallback policy.

### 7. Setup explains itself

`addon add` and the setup page run a sample search. `velvet-brain doctor` does not; add it under `--probe`. A sample never presses play.

| The sample shows | Advice |
| :--- | :--- |
| Only `nzbUrl` streams | In AIOStreams, use the **AIOStreams** service instead of **NNTP**. |
| Links on a different host than the addon, with an AIOStreams path | Add the addon to Velvet under the address AIOStreams itself uses (its `BASE_URL`). |
| Links with a login | Turn on AIOStreams' proxy for that service, so AIOStreams serves it. |

Count why links were dropped while parsing, and keep counts only: never a URL, host or user name. New response fields are optional and additive in `velvet-proto`.

Keep a short in-memory record per addon of recent play outcomes, as codes and times only. `doctor` can then say "last 6 plays: 4 × `ADDON_NOT_READY`, 2 × `ADDON_BASE_URL_MISMATCH`" with the fix for each.

A home AIOStreams on a private address still needs `velvet-brain addon add aiostreams --allow-private-network` on the brain host. The setup page cannot grant that, on purpose.

**Later, if needed:** a host-side `--connect-to` option, like curl's, so the brain can reach `aio.example.com` at `aiostreams:3000` without leaving the Docker network. Without it, a Docker user's relayed video goes out through their reverse proxy and back.

### 8. Ranking and auto-play

Velvet only auto-plays streams marked cached. It reads that from `⚡` or `+]` in the stream's name, which depends on the AIOStreams formatter.

- Read `streamData.service.cached` when AIOStreams sends it, as a strict boolean, and prefer it to the name. Apply it only to link streams, never to hash streams.
- AIOStreams sends `streamData` when its owner sets `PROVIDE_STREAM_DATA`, and to any client whose User-Agent starts with `AIO`. Velvet must not pretend to be one. Pin that in a test.
- `streamData` holds an NZB URL with an indexer key, and can hold private-tracker passkeys. `servers` holds Usenet logins. The parser reads the fields it needs and skips everything else without storing it.
- A stream with no positive cached signal stays in Choose Source and out of auto-play and automatic fallback.

### 9. Torrents through AIOStreams' own engine

AIOStreams' engine can stream a torrent from its own connection, on the same route as Usenet. It also marks a well-seeded torrent "cached". Pressing play in Velvet would then start a swarm download, and possibly an upload, from wherever AIOStreams runs, which is often the user's home.

Velvet can sometimes tell:

- At play time, the playback link carries a file-info blob whose `type` is `torrent` or `usenet`, as readable base64. A `torrent` link that ends on the engine route is the engine's own torrent. But AIOStreams' file-info store is on by default (`BUILTIN_DEBRID_FILEINFO_STORE`), and it replaces any blob longer than 500 base64 characters with a hash. Torrent blobs carry tracker lists, so they are probably the ones that most often cross that limit. Nobody has measured real blob sizes.
- When AIOStreams' proxy wraps the link, the proxy route serves the bytes and the type cannot be read.
- At scrape time, when `streamData` is present, a stream from service `aiostreams` whose type is not `usenet` is one. That needs the operator to set `PROVIDE_STREAM_DATA`.

**Default: refuse what Velvet can identify** with `ADDON_P2P_REFUSED`, and never auto-play one. The refusal is decided where the redirect to the engine route is read, before it is followed: the engine gets no request, on a first resolve or on a relay's refresh, because one request may be what starts the download. A relay that was playing through the proxy and whose refresh would land on the engine as a torrent ends there. A host-side `--allow-p2p-engine` on the addon turns it on. When the type can't be read, the stream is relayed: refusing those would refuse Usenet too. With AIOStreams' default settings that will often be the case, so this is a best effort and not a guarantee. Someone who wants no torrents from their own connection should turn off AIOStreams' torrent engine, and the user guide says so.

Read only the type field from the link; the rest of that blob can hold an NZB URL with an indexer key.

### 10. TorBox links

`leaks_secret` refuses any redirect target with a `token` parameter, and TorBox's download links have one.

Velvet's own TorBox path already refuses a download link that contains the configured TorBox key, and that path works. So the `token` on a download link is not the account key. That is an inference from shipped behaviour, not a live test, and two reviewers read TorBox's docs the other way.

**Rule, once one real link confirms it:** allow `token` only when all of these hold. The target is https on port 443. The host is one label under a confirmed TorBox CDN domain. The path is the confirmed download shape. `token` appears once and is a UUID. No other credential-like parameter is present. Every other secret check still runs on the whole URL, including the token's value.

`api.torbox.app?token=` carries the account key and stays refused. This ships as its own change after confirmation. If the token turns out to be the account key, these links are relayed instead and never handed out.

## Security

| Risk | Guard |
| :--- | :--- |
| The brain becomes an open proxy | Only links from a configured addon's own response, and only on that addon's exact origin. Clients send a relay id and a grant, never a URL. |
| The relay reaches the home network | Private addresses only on the addon's own origin, only with the host-side opt-in. No redirect is followed during a stream. The address is pinned per relay. |
| The addon's key leaks | URLs never leave the plugin host crate. Types that hold one cannot print it. Errors are fixed text. |
| A grant leaks | Signed, six hours, one file, dead when the addon changes or the play is released. Kept out of request logs and the Android log. |
| Hostile bytes on the brain's origin | Type allowlist and sandbox headers, shared with adapters. No upstream header is copied. |
| A swapped or truncated file | Exact total on every range, identity encoding only, `ETag` compared on refresh. |
| Slots held forever | Downstream stall timeout, per-relay cap, separate probe pool. |
| Money spent on retries | Failure memory, rate-limit cool-down, and the per-title budget. |

A grant travels in a URL over plain http on a home network, as adapter and local media grants already do. Binding grants to the network they were issued on is a separate hardening for all three routes.

## Tests

A fake AIOStreams server drives most of these, in `crates/velvet-plugins` for the classifier and in a new `crates/velvet-brain/tests/addon_relay_e2e.rs` for the relay.

**Classifier**

- All five redirect statuses. The last allowed follow and one too many. Relative, duplicate, blank and oversized `Location`. Same host on another port or scheme. A cross-host link that redirects back to the addon.
- A redirect to a clip is never fetched. Each clip name gives its code. The next play from the same addon works.
- A stalled body with a huge declared size does not hold the probe.
- A `200` clip, a tiny `206`, a `206` with gzip, a playlist type, a season-pack episode with no advertised size.
- A self-served link on another host gives `ADDON_BASE_URL_MISMATCH` and nothing about that host appears anywhere.
- `Direct` makes no request to the CDN, and a cached target is re-checked against current secrets.
- Scheme downgrade on a private addon, the three IPv6 ranges, port 0, a doubled trailing dot.

**Cost limits**

- Concurrent plays of one ticket make one upstream request and share its failure.
- A third failing play of one title from one addon within five minutes is answered locally.
- With every resolve slot taken, the caller still gets an answer by the 40 s deadline.

**Relay**

- Full, mid-file, open-ended and suffix ranges return the right bytes. `HEAD` and 416 touch no upstream.
- A play and 20 seeks make exactly one request to a redirecting playback link.
- A mid-seek redirect is never followed. A changed total, a wrong span, an overrun and a truncation each fail cleanly.
- Concurrent 403s trigger one refresh. A refresh that returns a clip, a different size, or a CDN link fails. A late answer for an old link starts nothing.
- A client that stops reading frees its slot. Eight streams on one addon leave an adapter playing; the ninth gets 503 quickly.
- A hostile upstream sending `text/html`, `Set-Cookie` and `Content-Disposition`: none of it reaches the client. Client cookies and `Authorization` never reach upstream.

**Privacy and lifetime**

- Sentinel values planted in the addon URL, the resolved link, `Location`, the file name, `nzbUrl`, `servers` and `streamData` appear in no response, log line, `Debug` output, FFmpeg argument or diagnostics.
- A forged, expired, cross-addon or extra-parameter grant gets 404. The request span shows a masked path.
- Removing and re-adding the same addon URL does not revive a ticket or a grant, and stops a stream in progress.
- A new play while an old body is still streaming leaves the old one intact.

**Watch Here and clients**

- A direct lane for an addon source emits the session file URL, never an empty or outside URL.
- A remux with a 12 s cold header wait succeeds. A probe timeout on the first candidate does not resolve a second.
- Each error code takes the right branch in the source loop, for automatic and hand-picked sources.
- Android: the fallback policy per code, and no capability in the log line. webOS: the same policy, the error shown, the player stopped when the queue runs out.

**Unchanged:** existing debrid, adapter, local and Watch Here tests pass. Run `./scripts/verify.sh --tier1`, then `--cross`. The cross lane lints Windows and macOS targets; it does not run on them, so CI on those platforms is still the proof.

### Live check before any claim

Needs a real AIOStreams with a Usenet provider and an indexer.

- [ ] 1080p and 4K HDR start, seek to the middle and to 90% of a 50 GB file, and resume, on Fire TV and webOS
- [ ] A release packed in RAR seeks
- [ ] Two TVs at once
- [ ] Watch Here on a phone over Tailscale; TV-to-phone handoff mid-movie
- [ ] A dead release shows the right message, falls through once, and costs no more than the budget allows
- [ ] AIOStreams behind a reverse proxy with a different `BASE_URL` gives the mismatch message
- [ ] Count requests AIOStreams and the indexer see for one play and ten seeks
- [ ] Does a seek ever drop mid-body? This decides the "resume mid-body" question
- [ ] webOS plays MKV from a URL with no `.mkv` in it
- [ ] Start time through Velvet against the same stream in Stremio
- [ ] One real TorBox link: its host, its path shape, and whether its token differs from the account key

## Build order

Each package builds and passes its tests alone. Estimates are working days for one person.

| # | Package | Where | Days |
| :--- | :--- | :--- | :--- |
| 1 | **Per-link failures.** Remove the addon-wide disable. Classifier, clip table, error codes, one deadline, failure memory, cool-down and budget, Watch Here's source loop, link-rule tightening. Self-served streams are refused one at a time. | `velvet-plugins`, `velvet-brain` | 3 |
| 2 | **TV apps.** Log scrub, fallback policy, error display, webOS timeout. | Android, webOS | 2 |
| 3 | **Relay groundwork.** Shared relay loop and limiter with adapters as the only caller. Sparse probe reader behind a trait. No behaviour change. | `velvet-brain` | 2 |
| 4 | **Streaming transport and relay state.** Transport method, `AddonPlayback`, relay registry, incarnation, refresh. The brain still refuses relays. | `velvet-plugins` | 3 |
| 5 | **Media route and TV play.** Grants, route, limits, stall timeout, container type. Torrent-engine refusal. | `velvet-brain` | 2 |
| 6 | **Watch Here and handoff.** Exhaustive-match refactor, then `SourceOrigin::Addon`, probes, subtitle windows, longer waits. | `velvet-brain`, web remote | 3 |
| 7 | **Setup, ranking, docs.** Sample reasons, `doctor --probe`, outcome record, `streamData`, user guide, site wording. | all | 2 |
| 8 | **Live check** and what it turns up | devices | 1–2 |

About 18 days of work. Packages 1, 2 and 3 touch different files and run in parallel. Packages 1 and 2 are worth releasing alone: they fix the three bugs above for people who never touch Usenet. The TorBox rule lands separately whenever a real link confirms it.

**Docs to update in package 7:** [PLUGINS.md](PLUGINS.md) (the debrid-mode section still describes the addon-wide disable), [ARCHITECTURE.md](ARCHITECTURE.md) (new route), [AGENT-SETUP.md](AGENT-SETUP.md) (error codes, sample fields), a new `for-users/AIOSTREAMS.md`, [for-users/STREMIO.md](for-users/STREMIO.md), [for-users/LOCAL-LIBRARIES.md](for-users/LOCAL-LIBRARIES.md), the Usenet lines in [VISION.md](VISION.md) and `site/src/pages/guides.ts`, and reverse-proxy guidance to keep query strings out of access logs for media routes.

## Open questions

1. **Torrent-engine streams: refuse by default?** Section 9 assumes yes. This is a product call.
2. **TorBox.** One real link settles the CDN domains and whether the token is the account key.
3. **Do public AIOStreams instances enable the Usenet engine and proxy?** If not, the relay mostly helps people who host their own.
4. **Is home upload fast enough?** Away from home, every relayed byte goes through the home connection. Ship without a speed gate and watch the outcome record.
5. **What happens after six hours on pause?** The grant expires and the next play starts fresh from saved progress. A renewal path is possible if that turns out to matter.
6. **Can Velvet browse AIOStreams' Usenet library with no new code?** AIOStreams 2.39 exposes a read-only WebDAV view and a Jellyfin-compatible API, and Velvet already has adapters for both. Untested; worth a try as a complement.
