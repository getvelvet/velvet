# AIOStreams support

For installation and a one-title playback check, see [AIOStreams and Usenet](for-users/AIOSTREAMS.md).

## Scope and status

Velvet handles **video playback**. [AIOStreams](https://aiostreams.org/guides/usenet/)
searches the indexer, fetches the NZB, talks to the news server and unpacks the
file. The same HTTP relay can carry video from AIOStreams' proxy. Velvet
doesn't need the Usenet account credentials, an indexer client, an NZB parser
or a download queue. Browsing an AIOStreams library through WebDAV or
Jellyfin is outside the scope of this playback integration.

Verified against AIOStreams 2.39.0 (`0e65c2f`) using a running AIOStreams
instance and its real engine with a simulated indexer and news server. Paid
services and physical devices remain on the [live checklist](#live-provider-and-device-checks).

## Playback path

1. A Stremio search returns torrent hashes, URLs, or both. A torrent hash
   uses Velvet's own debrid plugins. For a usable video URL, the
   [plugin host](../crates/velvet-plugins/src/addons.rs) retains the link and
   returns an opaque ticket. Search never opens the video.
2. On play, the host resolves the ticket. A checked public HTTPS redirect
   can go straight to the player. A seekable file served by the configured
   addon goes through the Brain. One failing source leaves the rest usable.
3. For relayed playback, clients receive a temporary Brain media URL.
   Every viewer has a separate lifetime. A seek changes the byte range on
   the same file without repeating the paid playback request.

This keeps addon credentials off TVs and phones and lets an addon use an
address only the Brain can reach. It also puts every relayed byte through the
Brain. Remote playback depends on the upload capacity of the home connection.

## Implementation plan

| Step | What to verify | Status |
| --- | --- | --- |
| Classify links and limit retries | A failed release leaves the addon usable. Manual choices never cause an automatic retry on a different release. | Implemented |
| Share a bounded relay with library adapters | Each viewer can seek, stop and renew a stale target. The Brain keeps capacity for adapters. | Implemented |
| Connect TV playback | Android and webOS use the same failure policy. Unknown readiness requires a manual choice. | Implemented |
| Connect Watch Here | Check direct play, HLS, subtitles and handoff with the same file. | Implemented |
| Finish setup and diagnostics | A tested playback addon can satisfy setup. Safe outcome codes work without another search. | Implemented |
| Exercise AIOStreams and its engine | [Generated media and missing articles](#controlled-integration-check) | Verified locally |
| Check a provider and a physical player | [Tester steps](#live-provider-and-device-checks) | Pending |

## Design

### 1. Classify the playback link

A link must have size evidence and a reachable URL with no embedded login.
The host accepts up to 200 links per response. It issues a ticket for a title
and link using a per-boot key. A ticket stays stable across repeated searches,
expires after six hours and can be evicted sooner. The store holds at most
16,384 tickets.

The host admits four concurrent resolutions. Waiting for a slot, fetching
the first byte with `Range: bytes=0-0` and following at most three redirects
share a 40-second deadline. Public HTTPS is the default. A private-network
grant applies only to the addon's exact scheme, host and port. The resolver
pins DNS answers to the configured scope. The host checks each hop.

| Answer | Decision |
| --- | --- |
| Same-origin AIOStreams error clip | Classify the failure from the path without playing or fetching the clip. |
| Other same-origin redirect | Follow within the deadline and hop limit. |
| AIOStreams engine, proxy or clip on another origin | Refuse. Check `BASE_URL` and the address used to install the addon. |
| Different host with an eligible public HTTPS file | Return `AddonPlayback::Direct` after checking the host and URL for credential exposure. |
| Validated TorBox CDN (`*.tb-cdn.*`) redirect with `?token=` | Probe once on Public scope (never following redirects) and return `AddonPlayback::Relay` so the `?token=` URL stays inside the plugin host. |
| Seekable video at the configured origin | Return `AddonPlayback::Relay` with a hold on the file. |
| Full response ignoring the range, a playlist, a document, invalid framing or a tiny file | Refuse the source. Seek and resume need exact byte ranges. |

A relay needs an identity-encoded 206 with a single valid
`Content-Range: bytes 0-0/N`. The total must be between 1 MiB and 1 TiB.
When the listing advertised at least 100 MiB, a response below 8 MiB is
treated as a stub. The measured total can differ from an indexer's size
because the indexer may have counted an archive.

### 2. Failures and what they cost

Several taps on the same ticket share one attempt. A completed failure can
be reused locally. AIOStreams' `downloading` clip maps to a 30-second wait.
Missing or failed sources generally wait 60 seconds. Account and rate-limit
failures wait 120 seconds. An incompatible file, refused engine torrent or
base URL mismatch can stay refused for the ticket's lifetime.

Two chargeable failures for one addon and title within five minutes pause
further attempts for that pair. A refused or timed-out first range counts,
as does a body that stalls or closes before delivering any video. Parallel range
failures count once per start. Probes, cancelled reads, ordinary connection
failures before the request is answered, and failed seeks after the first
delivered byte do not spend another start. A rate limit also pauses new
resolutions for that addon for 30 seconds by default, or the upstream
`Retry-After` clamped to 10–300 seconds. These limits bound Velvet's retries.
An addon can make more than one indexer or provider request for a single play.

The TV apps and Watch Here use the same [error codes](AGENT-SETUP.md#custom-addon-endpoints).
HTTP status alone does not determine fallback. The Brain maps each
`PlaybackError` to a fixed code. Upstream error bodies and URLs stay private.

**What a failure does to the next source**

| Code | Other sources from the same addon | Sources from other addons |
| :--- | :--- | :--- |
| `ADDON_RATE_LIMITED`, `ADDON_RETRY_PAUSED`, `ADDON_ACCOUNT`, `ADDON_BASE_URL_MISMATCH`, `PLAYBACK_EXPIRED` | Skip all | Continue |
| `ADDON_NOT_READY`, `ADDON_SOURCE_GONE`, `ADDON_STREAM_UNSUPPORTED`, `ADDON_P2P_REFUSED`, `ADDON_PLAYBACK_FAILED` | Try at most one more | Continue |
| `ADDON_PLAYBACK_BUSY` | Stop | Stop |

On TV, `PIN_CONFLICT` also stops the entire queue. An episode list can go
stale after a restart or account change. Choosing again prevents an automatic
Usenet grab from that list. Watch Here does not use TV season offers.

When a viewer picks a source by hand, report its own error. Never silently
spend quota on a different source.

### 3. The relay, inside the plugin host

The [relay registry](../crates/velvet-plugins/src/relay.rs) owns the upstream
URL, pinned address, total size and available file validators. It exposes
an `AddonRelay` handle and a `RelayHold`. It admits up to 256 relays. A held
relay can live for six hours. A short reuse window lets a quick restart use
the same file. An idle relay without a holder can be reclaimed under pressure.

Every range must agree with the original file's total, byte span, identity
encoding and validators. The host rejects conflicting or oversized data and
terminates an incomplete response. It never splices a second response into
a partial one. A file change retires the relay. Reconfiguring the addon
invalidates the old tickets and grants, even if the same id is later reused.

A stale file URL can answer 401, 403, 404 or 410. Viewers share one refresh
of the original playback link. A range redirect is never followed. Refresh
is limited to two attempts per relay, at least ten minutes apart. A stale
answer from a previous generation cannot overwrite a newer file. A metadata
probe cannot trigger a paid refresh or count as the viewer's first byte.

### 4. Serving it from the Brain

[Addon media](../crates/velvet-brain/src/addon_media.rs) issues a random
relay id and a signed, six-hour grant bound to an active play. The player
uses the Brain's `direct_url` and retains the `lease_id`. A relay id alone
cannot open the route. The set of plays is bounded at 1,024 overall and
64 per device. Each play owns a hold. Stop, release, expiry or failure ends
that play's streams without invalidating another viewer.

`GET /api/v1/addons/media/{relay_id}` supports the full file and one byte
range. `HEAD` reports the full length, ignoring Range and without opening a
body. Unknown, expired and released grants answer 404. Media responses use
private headers, no compression and no CORS. The relay forwards bytes, never
client cookies or upstream headers. It identifies the container from a
bounded sample where needed, and skips LAN ignition and extra read-ahead.

The [shared relay](../crates/velvet-brain/src/relay.rs) allows 32 concurrent
streams overall, up to 24 from addons, eight per source and four per addon
file. This reserves capacity for library adapters. An upstream that stops
sending gets 30 seconds. A downstream that stops reading gets 120 seconds.
Shutdown and release interrupt blocked streams.

### 5. Watch Here and handoff

Watch Here reads an addon relay through its own session. Browser file requests
and FFmpeg's loopback input use the shared viewer limits. Neither receives an
upstream link. A phone taking over a TV stream can hold the same file without
resolving it a second time. Ending one session drops that session's hold.

After a successful ticket redirects to a public CDN, Watch Here can still
try another provider if the browser needs a handoff. It won't spend another
grab on the same addon. For a relayed file it keeps that file for handoff.
Direct LAN playback forwards the TV's resume hints. A CDN redirect alone
doesn't identify the underlying debrid account.

Container probes and embedded subtitle windows use bounded range reads and
a separate pool of four slots. A container probe has up to ten seconds within
the play deadline. FFmpeg gets a 25-second input timeout for an addon.
It writes segments in its working directory, so a relative Brain data path
works too. If the probe times out or the browser cannot decode the selected
video, Watch Here offers an external player for that file. Searching for
another release at this point could spend another grab. If the file's tracks
miss a language the viewer requires, Watch Here goes on to sources that cost
nothing: the library, media servers and the viewer's own debrid account.
It doesn't open another ticket in its place, from any addon. External subtitle
search uses the title. Addon streams have no library sidecar directory.

### 6. TV apps

A TV receives the same play response shape it uses for other sources.
Android and webOS preserve a manual choice, limit automatic fallback as in
section 2 and display the Brain's error when no source starts. Android avoids
extra chapter reads for a relayed file and strips private playback details
from error logs. The webOS play request has a 50-second timeout, longer than
the Brain's 42-second play budget. It clears failed player state before
showing the error.

### 7. Setup explains itself

The [setup guide](for-users/AIOSTREAMS.md) covers public and private instances.
Validation checks a manifest and can search one movie for a stream addon.
It recognizes bare NZBs, URLs requiring a login, address mismatches, missing
size evidence and unreachable or invalid links. A manifest can be healthy
even if a particular sample has no useful results. A subtitle-only addon
doesn't need a movie search.

The setup page and CLI save a positive video link sample as `playback_links`.
TMDb plus an active playback addon satisfies streaming setup. An addon with
only hashes still needs a provider. A temporary change cannot complete
durable setup. The operator can declare an existing source that the sample
missed. See [the configuration reference](PLUGINS.md#behaviour).

`velvet-brain doctor` can use the running Brain's recent results without a
network probe. The remote shows the latest result for each addon under
**Diagnostics → Stream sources**. A live check or `--probe` also fetches
the manifest and can run a sample search. The history records up to six
completed ticket resolutions per active addon from the last
hour, newest first, with a code and age only. Repeated attempts answered
locally are still requests. `RESOLVED` is evidence that the host found a
source. It says nothing about delivered bytes or decoded frames. History
does not survive a restart or an addon replacement.

### 8. Ranking and auto-play

AIOStreams can include `streamData` in a result. Velvet reads only the
fields needed to recognize the service, Usenet source and cache signal.
It ignores unknown data and never carries the object into the candidate.
Without a structured signal it uses recognized name hints such as a
lightning bolt. A known native torrent is never promoted by a formatter.
For info hashes the Brain checks its own debrid account.

Automatic TV selections and their backups must be cached, have a positive
score and pass the device veto checks. A manual choice remains possible
when cache status is unknown. Manual selection never overrides a network
or torrent restriction.

### 9. Torrents through AIOStreams' own engine

The engine can download torrents on its own internet connection. A torrent
and a Usenet stream can share the same engine route. When the playback link
identifies a torrent and the redirect points to the engine, Velvet refuses
the request before contacting that engine unless the operator has allowed
it. The same policy applies on refresh. The grant is local to the configured
addon and cannot be set over HTTP.

A proxy or an opaque link can hide the source. To rule out the engine's
own P2P traffic, disable `TORRENT_ENGINE` on the AIOStreams instance. See
the [upstream settings](https://aiostreams.org/configuration/environment-variables/).

### 10. TorBox links

TorBox's live `/v1/api/torrents/requestdl` endpoint returns CDN download URLs
on `*.tb-cdn.*` (such as `https://nexus-XXX.cnam.tb-cdn.io/<path>?token=<api_key>`)
carrying the account's TorBox API key in `?token=`. Those URLs are never safe to
hand directly to a TV or phone.

- **AIOStreams / addons:** Redirects to validated HTTPS port-443 TorBox CDN hosts
  (`*.tb-cdn.{io,cx,pw,sh,st,to,earth}`) with a single `token` parameter and no
  other credential exposure are probed once on `Public` scope (never inheriting
  an addon's private-network opt-in) and relayed through Velvet Brain via
  `AddonPlayback::Relay`. All other credential-bearing cross-origin redirects
  (arbitrary hosts, other credential query parameters, or unrelated secrets) are
  still refused with `LeaksSecret` without contacting the target.
- **Direct TorBox plugin:** Sealed at the host/guest boundary so the Wasm guest
  never sees the API key, probed on `Public` scope, and served through the same
  signed Brain media relay.
- **Bandwidth:** Relayed TorBox bytes flow through Velvet Brain, so remote
  playback uses the home connection's upload capacity.

## Verification

[Plugin tests](../crates/velvet-plugins/tests/addon_relay.rs) cover range
validation, concurrent refresh, cancellation, failure accounting, removal
and expiry. [Brain tests](../crates/velvet-brain/tests/addon_relay_e2e.rs)
exercise playback over HTTP, including isolation between viewers, adapter
capacity and the behavior of slow or interrupted streams. Test fixtures
use generated video or known bytes. No personal provider credentials are
needed. Run each command from the repository root.

```sh
cargo test --locked -p velvet-plugins --test addon_playback --test addon_relay
cargo test --locked -p velvet-brain --test addon_relay_e2e
./scripts/verify.sh --tier2
./scripts/verify.sh --cross
```

### Controlled integration check

[The optional integration test](../scripts/check-aiostreams.py) needs Linux
with unprivileged user namespaces, bubblewrap, Python 3.9 or newer, Node 24
or newer and FFmpeg with libx264. The UHD case also needs libx265. Supply
a disposable build of [AIOStreams 2.39.0](https://github.com/Viren070/AIOStreams/tree/0e65c2f)
and the [1.2.7 engine](https://github.com/AIOStreams/engine/releases/tag/v1.2.7)
for the host architecture. Check the engine release's SHA256SUMS before use.

In the clean AIOStreams source tree, use its pinned pnpm version.

```sh
pnpm --filter '@aiostreams/server...' install --frozen-lockfile
pnpm --filter '@aiostreams/server...' run build
cp -R packages/server/src/static packages/server/dist/
```

Back in the Velvet tree, set `AIO_TREE` to the build directory and
`AIO_ENGINE` to the extracted executable. No running server or manifest link
is needed. The command starts fresh processes inside a network namespace
and discards their data on exit. Repeat with `--case mkv`, `--case uhd` and
`--case missing`. Add `--tmdb-plugin plugins/dist/tmdb.component.wasm` to
validate the running Brain with `doctor --json`. This uses the locally built
catalog component with a generated test key.

```sh
cargo build --locked -p velvet-brain --bin velvet-brain
python3 scripts/check-aiostreams.py --server-tree "$AIO_TREE" --engine "$AIO_ENGINE" --case mp4
```

The December 2026 check used AIOStreams 2.39.0 with its Linux engine
1.2.7, Velvet and FFmpeg on loopback in an isolated network namespace.
A local Newznab fixture returned a single NZB. A simulated NNTP provider
served the generated file in 700,000-byte yEnc parts. Separate fixture
responses supplied title metadata. No request could reach an external
indexer or provider.

For each sample, the test added the addon through the CLI, resolved
a title, selected one result, checked the media type and length, verified
ten nonsequential byte ranges against the original file, then compared the
full response byte for byte. For the 1080p MKV it also compared two 64 KiB
ranges that each crossed a different RAR volume boundary.

Stopping playback invalidated the old media URL. The test then started a
fresh TV play and a Watch Here session for the same source. After the TV
released its lease, the phone could still issue a ticket for an external
player. The ticket served the expected bytes and stopped working when
revoked. Each sample used one NZB grab, including replay.

| Input | Duration | Extra metadata | Video bytes verified |
| --- | ---: | --- | ---: |
| 1080p H.264 / AAC MP4 | 28 s | Enabled | 45,923,076 |
| 1080p H.264 / AAC MKV with SubRip, three RAR volumes | 120 s | Disabled | 197,193,180 |
| 2160p 10-bit HEVC MKV with HDR metadata, one RAR volume | 28 s | Enabled | 17,821,019 |

The MP4 run enabled LAN buffering for loopback clients. The TV received
only the addon relay URL, so a seek still used a single media path.

For a simulated phone with 1080p H.264 and AAC support, Watch Here served
the MP4 directly, remuxed the 1080p MKV to HLS and offered handoff for the
4K file. The Brain ranked both 1080p samples for automatic play, one from
structured metadata and one from the addon's formatted ready marker.
FFmpeg decoded audio and video from the MP4 and from the first, middle
and last HLS fragments. The TV and phone subtitle endpoints returned
all three cues from the MKV across two one-minute WebVTT windows.

A fourth run made the news server return 430 for every article. Velvet
reported `ADDON_SOURCE_GONE` for three immediate play requests. The indexer
saw one grab. The live doctor reported the outcome codes and their ages
without a title or URL.

Both [RAR5](https://www.rarlab.com/technote.htm) archives held a single
uncompressed file. These short checks cannot establish sustained throughput,
provider retention, recovery from missing parts, support for compressed or
password-protected archives, device codec support or HDR output.

### Live provider and device checks

Begin with [one known-good title](for-users/AIOSTREAMS.md#try-one-title).
Use only an account the tester already controls, with permission to spend
its quota. Keep all links, keys and account details out of reports. A
single result and its error code are more useful than a dump of logs.

- [ ] Check first picture, audio, seek to 50% and 90%, stop and resume on
      Fire TV or Android TV and on webOS. Include an MKV and a large 4K
      title where available.
- [ ] Try an archive normally served by that setup. Record any dropped
      reads or long pauses and whether the same file plays elsewhere.
- [ ] Try two viewers, then a TV-to-phone handoff. Check embedded captions,
      a remote connection and the return to the TV.
- [ ] For an ordinary failure, record the displayed code and whether the
      automatic queue moved on. Compare search, grab and transfer counts
      using the provider's own counters. Do not deliberately exhaust quota.
- [ ] If a proxy is present, check that its origin matches `BASE_URL`, it
      preserves Range and it omits private paths and query strings from logs.
