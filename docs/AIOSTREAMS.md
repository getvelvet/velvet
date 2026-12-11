# AIOStreams support

**Status:** proposed, nothing here is built yet. Written 2026-12-10 against AIOStreams 2.39.0 (`f947225`) and Velvet `a68c84c`.

## Summary

AIOStreams is a Stremio addon, and Velvet already scrapes it. What Velvet can't do is play a stream that AIOStreams serves from its own server. That rules out its Usenet engine and anything behind its proxy.

This spec lets the brain relay those streams to the TV. The addon's URL stays on the brain, as it does today.

**What Velvet can claim afterwards:** works with AIOStreams, including Usenet through AIOStreams. Velvet itself does not support Usenet: it never searches an indexer, reads an NZB, or talks to a Usenet provider. The "Not a media-acquisition suite" line in [VISION.md](VISION.md) still holds.

## What happens today

When you press play on a link-only addon stream, the brain follows the link and looks at where it ends up (`resolve_playback` in `crates/velvet-plugins/src/addons.rs`).

| Where the link ends up | Today | After this spec |
| :--- | :--- | :--- |
| A debrid CDN (public https, another host) | Plays directly | No change |
| TorBox's CDN | Refused: `token=` looks like a leaked key | Plays directly |
| Video served by AIOStreams (Usenet engine, built-in proxy) | Refused, then the addon is disabled | **Relayed by the brain** |
| An AIOStreams error clip ("downloading", "rate limited") | Refused, then the addon is disabled | Clear error, addon keeps working |
| A URL with a login in it (NzbDAV, AltMount, Easynews) | Refused | Still refused, with a fix in the message |
| No URL, only `nzbUrl` (AIOStreams' "NNTP" service) | Dropped silently | Still dropped, but setup says why |

### Two bugs to fix first

Both affect ordinary debrid users, so phase 1 can ship without the rest.

1. **One failed play disables AIOStreams.** AIOStreams reports failures by redirecting to a short video such as `/static/downloading.mp4`. Velvet follows it, sees a video, decides the addon "streams through its own proxy", and skips all of that addon's links until its URL changes or the brain restarts. Reproduced against a local server that redirects the same way.
2. **TorBox links are refused.** `leaks_secret` rejects any URL with a `token` parameter. TorBox's API documents that parameter on its normal CDN links. Reproduced with a link in the documented shape, not with a live account.

## Goals

1. Press play on an AIOStreams Usenet result and it plays, with working seek and resume, on Android TV, Fire TV and webOS.
2. The same stream works in Watch Here and in TV-to-phone handoff.
3. The addon's URL, keys and redirect targets never reach a client, a log or an error message.
4. A failed stream says what went wrong, and other streams keep working.
5. Debrid links keep going straight to the CDN.

**Not goals:** indexer search, NZB handling or NNTP in Velvet; installing or managing AIOStreams; playing URLs that contain a login; per-stream `proxyHeaders`; read-ahead or container probing before you press play.

## Design

### 1. Classify each redirect

Replace the automatic same-origin redirect following with a manual loop of at most 3 hops. Each hop is a `GET` with `Range: bytes=0-0` that reads headers only. AIOStreams answers `HEAD` with 405 on its playback route.

This needs a new `HttpTransport` method that does not follow redirects and does not read the body. The existing `send_no_redirect` reads the body, so it fails on a large video.

For each response, in order:

| Response | Result |
| :--- | :--- |
| Redirect to `/static/<name>.mp4` on the link's own host | `AddonRefused(reason)`, from the table in section 4 |
| Any other redirect to the same origin | Follow it |
| Redirect to another host that passes today's checks | `Direct`: hand out the URL, as now |
| Redirect to another host that fails them | `UnsafeTarget` or `LeaksSecret`, as now |
| Redirect to the same host on another port or scheme | `NoRedirect`, as now |
| `206` with a valid `Content-Range` | `Relay`, unless it is too small (below) |
| `200` | `NotSeekable`: the server ignored `Range` |
| Anything else | `Addon(Status)`, as now |

**Too small:** if the file is under 8 MiB and the stream advertised at least 100 MiB, treat it as an error clip. AIOStreams' clips are 15–31 KB. This catches clips from other addons too.

The total budget goes from 20 s to 40 s. AIOStreams tries several releases before answering, and the Android app waits 45 s.

Delete `proxy_addons` and `PlaybackError::ProxyOnly`. Nothing disables a whole addon any more.

**TorBox:** allow a `token` parameter only when the target is on TorBox's CDN domain. Confirm that domain with a live link first. `api.torbox.app?token=` carries the account key and must stay refused.

### 2. Keep the URL in the plugin host

```rust
pub enum AddonPlayback {
    Direct(ResolvedPlayback),
    Relay(AddonRelay),          // addon id, ticket, filename, exact size; no URL
}

impl PluginHost {
    pub async fn resolve_playback(&self, stream_id: &str) -> Result<AddonPlayback, PlaybackError>;
    /// Opens a byte range of a stream that resolved to `Relay`.
    pub async fn open_relay(&self, relay: &AddonRelay, range: ByteRange) -> Result<RelayBody, PlaybackError>;
}
```

`AddonRelay` has no URL to leak, so deriving `Debug` on it is safe. The ticket store keeps the resolved URL and its exact size.

**Range requests go to the resolved URL, never to the playback link.** The playback link can cost an indexer download each time. It is requested when you press play, reused for 10 minutes, and requested again only in this case:

- A range request gets 401, 403, 404 or 410. The brain re-resolves once, shared between waiting requests, and retries once.
- If the new file's size differs, AIOStreams switched releases. The relay fails instead of splicing two files together, and the TV moves to its next source.

Playing a stream refreshes its ticket, so a long pause does not expire it.

### 3. Serve it from the brain

`GET` and `HEAD /api/v1/addons/media/{ticket}?t=<capability>`, mounted beside the adapter media routes.

- **Capability:** reuse `AdapterTickets` with a new scope. Signed, 6 hours, tied to the addon's current URL. It stays in the query so the request log, which records paths only, never sees it.
- **Relay:** pull the streaming loop out of `relay_adapter_media` and share it. That keeps its range validation, truncation checks, idle timeout, content-type allowlist and sandbox headers. No upstream header is copied through.
- **Limits:** the existing 32 streams total and 8 per addon. Wait up to 20 s for upstream headers instead of 10 s, because a cold Usenet seek is slow.
- **Addon changed or removed:** running streams stop, as they do for adapters.

`/streams/play` returns this URL as `direct_url`, exactly like a Jellyfin or WebDAV play. **No TV or webOS change is needed.** There is no `lan_stream_url`, because the brain is already in the path.

### 4. Say what went wrong

| AIOStreams clip | Code | Message |
| :--- | :--- | :--- |
| `downloading` | `ADDON_NOT_READY` (503) | The addon is still fetching this. Try again in a minute, or pick another source. |
| `429`, `store_limit_exceeded`, `content_proxy_limit_reached` | `ADDON_RATE_LIMITED` (429) | The addon or its provider hit a limit. |
| `401`, `403`, `payment_required` | `ADDON_ACCOUNT` (502) | The addon's account was rejected. Check its settings. |
| `download_failed`, `no_matching_file`, `unavailable_for_legal_reasons` | `ADDON_SOURCE_GONE` (502) | This source is missing or incomplete. Pick another. |
| `500`, anything else | `ADDON_PLAYBACK_FAILED` (502) | The addon couldn't play this. |

Messages are fixed text, as now. The TV already tries its next source after a failure. It should stop on `ADDON_RATE_LIMITED` and `ADDON_ACCOUNT`, since retrying makes a limit worse. That is a small client follow-up and does not block release.

### 5. Watch Here and handoff

Add `SourceOrigin::Addon`. These places branch on the source type, and each needs an addon case:

| Place | Addon behavior |
| :--- | :--- |
| `watch.rs`, `Lane::Direct` via CDN | **Must use the session's `/file` URL.** Left alone, this branch would send the browser an empty URL. |
| `watch.rs`, `upstream_allowed` | The ticket is live and its addon is unchanged |
| `watch/proxy.rs`, `relay` | `open_relay` |
| `watch.rs`, embedded subtitle windows | A range reader over `open_relay` |
| `plans.rs`, `probe_source` | The same range reader |
| `http.rs`, both play paths | Build the new origin from `AddonPlayback::Relay` |

Replace the paired `local()`/`adapter()` checks with one exhaustive `match` where practical, so a future source type cannot miss a case.

### 6. Make setup explain itself

`velvet-brain doctor`, the setup page and `addon add` run a sample search. Extend `StreamSample` with the reasons links were dropped:

| Sample shows | Advice |
| :--- | :--- |
| Only `nzbUrl` streams | In AIOStreams, use the **AIOStreams** service instead of **NNTP**. |
| Links with a login | Set the **AIOStreams Auth Token** on that service, so AIOStreams proxies it. |
| Links on a different host than the addon, over http or on a private address | Set AIOStreams' `BASE_URL` to the address you gave Velvet. |

A home AIOStreams uses http on a private address, so it needs `velvet-brain addon add aiostreams --allow-private-network` on the brain host. The setup page cannot grant that, on purpose. The setup guide needs to say so.

### 7. Ranking and auto-play

Velvet only auto-plays streams marked cached. It reads that from `⚡` or `+]` in the stream's name, which depends on the AIOStreams formatter, so Usenet results may never auto-play.

When AIOStreams sends structured `streamData`, read `service.cached` from it and prefer it over the name. AIOStreams sends this when its owner sets `PROVIDE_STREAM_DATA` to `true` or to the brain's IP. It also sends it to any client whose User-Agent starts with `AIO`; Velvet must not pretend to be one.

`streamData` can contain an NZB URL with an indexer key. The parser must read only `service.cached` and discard the rest unread.

## Security

| Risk | Guard |
| :--- | :--- |
| The brain becomes an open proxy | Only links from a configured addon's own response are relayed. Clients send a ticket id and never a URL. |
| The relay reaches the home network | Same rule as today: private addresses only on the addon's own host and port, and only with the host-side opt-in. DNS stays pinned. |
| The addon's key leaks | The URL never leaves the plugin host crate. Every new error is fixed text. |
| Hostile bytes on the brain's origin | Content-type allowlist and sandbox headers, shared with adapters. |
| A capability is copied | Signed, 6 hours, one stream, dies with the addon. |

**P2P note:** AIOStreams' engine can also stream torrents directly from the user's own connection, and Velvet cannot reliably tell those apart. The relay plays them. Velvet never joins a swarm, but the setup guide should mention it.

## Tests

A new `crates/velvet-brain/tests/addon_relay_e2e.rs` runs against a fake AIOStreams server.

**Plays**
- Playback link → same-origin redirect → 206 relays the right bytes for full, mid-file and suffix ranges, plus `HEAD`.
- A play and 20 seeks make exactly one request to the playback link.
- Watch Here plays the same stream, and its session JSON contains no addon URL.

**Fails cleanly**
- Each `/static/*.mp4` gives its own code. The next play from the same addon works.
- A tiny 206, a `200` that ignores `Range`, a truncated body, and an engine that redirects to a clip mid-seek.
- An expired upstream URL re-resolves once. A size change fails instead of splicing.

**Stays private**
- The addon's URL, config and engine token appear in no response, log or `Debug` output.
- A forged, expired or cross-addon capability gets 404. Removing the addon stops a running stream.
- A link to another private host, a login in the URL, and a redirect to a router address are all refused.

**Unchanged:** existing debrid-mode ticket tests pass, apart from the `ProxyOnly` assertions this spec removes. Run `./scripts/verify.sh --tier1`, then `--cross` for Windows and macOS.

### Live check before release

Needs a real AIOStreams instance with a Usenet provider and an indexer.

- [ ] 1080p and 4K HDR start, seek to the middle, and resume, on Fire TV and webOS
- [ ] Watch Here on a phone over Tailscale
- [ ] TV-to-phone handoff mid-movie
- [ ] A dead release shows the right message and falls through to the next source
- [ ] TorBox torrents through AIOStreams play
- [ ] Start time through Velvet against the same stream in Stremio; investigate if Velvet adds more than 500 ms

## Build order

| Phase | Work | Estimate |
| :--- | :--- | :--- |
| 1. Bug fixes | Redirect classifier, error clips, TorBox rule. Self-served streams are still refused, but one at a time. | 1 day |
| 2. Relay | `AddonPlayback`, shared relay loop, media route, TV play | 2–3 days |
| 3. Watch Here | `SourceOrigin::Addon`, range reader, handoff | 1–2 days |
| 4. Setup and docs | Sample advice, `streamData`, guide, docs | 1–2 days |

About 5–8 days. Phases 1 and 2 can each ship alone.

**Docs to update in phase 4:** [PLUGINS.md](PLUGINS.md) (debrid-mode section), [ARCHITECTURE.md](ARCHITECTURE.md) (new route), [AGENT-SETUP.md](AGENT-SETUP.md) (error codes, sample fields), [for-users/STREMIO.md](for-users/STREMIO.md), [for-users/LOCAL-LIBRARIES.md](for-users/LOCAL-LIBRARIES.md), and the Usenet line in `site/src/pages/guides.ts`.

## Open questions

1. **What is TorBox's real CDN domain?** Needs one live link. Phase 1's TorBox fix waits on it; the rest does not.
2. **Is home upload fast enough?** Away from home, every relayed byte goes through the home connection. Velvet could hide streams above the link's speed. Recommended: ship without that and see.
3. **Should failed plays be capped?** Android TV tries up to 4 more sources, AIOStreams may try several releases for each, and each try can cost an indexer download. Recommended: measure in the live check first.
