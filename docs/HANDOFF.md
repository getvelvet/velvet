# Watch Here: TV ↔ phone handoff

You're watching on the TV, it's late, you go to bed. **Continue on this phone** picks the film up
five seconds before where the TV was, and the TV pauses only once the phone shows its first frame.
**Send to Living Room** hands it back the same way. Underneath sit three things this page covers:

1. A **fenced playhead lease**: one screen owns a title's position at a time, and a screen that
   lost it can't write over the one that has it.
2. **Plan → Commit**: every screen-changing action is previewed first, then committed once.
3. **Watch sessions**: the brain serves the phone the same print the TV was playing. It sends the
   file itself, remuxes it to fMP4 HLS, or hands off to Infuse, VLC or IINA.

Wire types live in [`crates/velvet-proto/src/watch.rs`](../crates/velvet-proto/src/watch.rs) and
`RemoteEvent` / `NowPlayingState` in [`crates/velvet-proto/src/lib.rs`](../crates/velvet-proto/src/lib.rs).

---

## 1. The playhead lease

Each viewer and unit pair (title, or season and episode) has one row in the durable `playheads`
table (`crates/velvet-db/src/works/playheads.rs`). The row records who owns the position and under
which `playback_id`.

- **Every play mints a `playback_id`.** `POST /api/v1/streams/play` returns it, and the TV uses it as
  its session id. `now_playing.playback_id` therefore names the exact source a phone can catch.
- **Acquiring the lease** happens on every play, and on a catch at the phone's first frame. The
  `epoch` only goes up when the owner changes. Each change of hands sends `playhead_moved` with
  `media_id` (as the displaced TV spells it, when the title goes by an IMDb and a TMDb id),
  `season`, `episode`, `position_secs`, `owner_name`, `playback_id`, `epoch`,
  `prev_playback_id` (the lease it replaced), `viewer_id` and, when the owner is a TV,
  `owner_device`. The household's playhead goes to every screen. A named viewer's never reaches
  the household's TVs: it goes only to the TVs whose lease it was or is now, and only while they
  are playing for that viewer or under one of the two ids.
- **The writer is the credential.** A device-bound TV bearer is that TV, and an enrolled remote
  speaks for no TV whatever `device_id` it sends. Only an open-LAN caller, which has nothing else,
  is taken at its `device_id`.
- **Progress is fenced.** `POST /api/v1/progress` takes the usual `WatchProgress` plus
  `playback_id`, `event_seq` and `device_id`:
  - Current players include `watched_secs` on non-Guest reports. This is cumulative active
    viewing time for the current playback ID. Pauses, buffering and seeks add no time.
    Release Radar uses it only after ownership and sequence checks pass. Older clients
    omit it, so Brain estimates viewing time from consecutive progress reports.
  - A report under the current lease, from the screen that owns it, with a rising `event_seq` is
    applied: `200 {"ok":true,"applied":true}`.
  - A report under a superseded `playback_id`, or from a screen that doesn't own the lease, changes
    nothing and is answered `200 {"ok":true,"applied":false,"reason":"superseded"}`, plus
    `owner_name` when known. Only this reason means the lease is gone.
  - A report from the owner that arrives out of order, or without an `event_seq` (or without a
    `playback_id`) once its lease has seen one, changes nothing and is answered
    `200 {"ok":true,"applied":false,"reason":"stale"}`. The lease is still the writer's; it never
    yields over this. Neither reply is a 4xx, so old clients don't retry storms.
  - A `playback_id` the brain has retired, or one already leased to another viewer or screen, never
    acquires a lease.
  - Older TVs sometimes omit `playback_id` from progress. Brain checks the reporting device
    or LAN peer against current and retired leases across viewers. A conflicting viewer,
    a different active playback ID or a superseded owner prevents the write.
    An older Android TV can announce a direct stream's local UUID in its first player
    state. Brain reserves a free unit for that viewer without recording a position.
    If another screen owns that unit, Brain remembers the rejected UUID so a
    reconnect or delayed stop cannot claim it for the TV’s default viewer.
    Reconnecting cannot replace an existing lease or reset its sequence floor.
  - History import (`/api/v1/progress/batch`) skips any unit whose household lease has a newer
    receipt. The check runs inside the import's own write transaction and matches legacy
    `media_id` aliases (`tv:`, `series:`) to their canonical title.
- **A source switch is fenced to what it replaces.** A TV that picks another source mid-title, or
  goes back because that source failed, sends `POST /api/v1/streams/play` with
  `expected_playback_id` and `strict_expected_playback_id: true`. The Brain swaps the lease only
  while that exact id still holds the unit on that same TV, checked before resolving and again
  inside the lease's transaction. Otherwise the reply is `409 {"code":"SUPERSEDED"}`, so a slow
  switch never retires a newer pick or a throw. Without the flag, `expected_playback_id` keeps its
  outage-recovery meaning: any lease this TV holds will do.
- **Switches keep the order they were picked in.** Each switch, recovery and rollback also sends
  `switch_seq`, a number that rises with every one the TV asks for. While the lease is still an
  unreported switch or recovery from the same `expected_playback_id` on that TV, a switch or rollback
  with a higher `switch_seq` replaces it, so a lost reply or a cancelled pick never blocks the next
  one. An equal or lower `switch_seq` is refused with the same `409`, so a slow cancelled pick never
  retires the one made after it. A lease minted without a `switch_seq` (a fresh play, a phone's cast)
  is never replaced this way: that needs the exact lease. Brain keeps the order in memory.
- **A switch dropped before it starts gives the unit back.** The new lease is minted while the old
  source still plays. If the TV then drops it, `POST /api/v1/streams/release` takes
  `abandoned_playback_id` (with `device_id` on an open LAN; `lease_id` may be omitted). While
  that lease is current, on that TV and unreported, the play it replaced becomes current again with
  its `event_seq` floor. Until the new source reports, the old one's progress is answered `stale`,
  not `superseded`, so the TV keeps playing. If the new source has not reported within 60 seconds,
  the old one's next report takes the unit back and is saved, so a lost reply or an older TV that
  never releases its switch cannot stop progress for good. A report with `playback_stopped` never
  does, nor one under a play that belonged to another screen.
- **Undo** restores the TV's lease with its `event_seq` floor, so a late report from before the
  catch still can't land.
- **A screen that loses the lease pauses.** The phone pauses on a `superseded` reply or on a
  `playhead_moved` for its unit under another id. The TV pauses on a `playhead_moved` for its unit
  from another screen that replaced its own `playback_id` (any other id, when an older brain sends
  no `prev_playback_id`). A `playhead_moved` naming the TV's own id (Undo) clears its yield, and it
  plays on with no new resolve. From then on it is *yielded*: it takes the moved position into its shelf,
  writes no stale copy of its own on pause, Back or stop, and a later resume starts where the other
  screen left off. Left paused and quiet, the TV dims into House Lights on the engine's own clock.
- **Sleep timer reports** carry `timer_bookmark_secs`, the position when the timer was set. The brain
  stores it on the lease and never marks a timer report watched.

## 2. Tonight's audience

See [Household profiles and Release Radar](PROFILES-AND-RADAR.md) for the viewer controls.
The room can use **Everyone**, a named profile with a stable `profile_id`, or **Guest night**.

- `GET /api/v1/profiles?device_id=…` returns the roster, active viewer and TV default.
  `POST /api/v1/profiles/select` checks the expected viewer and requires an idle TV.
  A confirmed switch can request a stop first. A TV credential can select only its own room.
  Without a `device_id` it chooses for a browser with no TV, which keeps the choice itself.
- `device_list` carries the room's `audience`. A temporary selection returns to the TV's
  default on disconnect or at the next local 4 AM. A saved profile or Guest night stays
  active until the TV is idle if playback crosses 4 AM, including a TV paused by Catch.
  A Brain restart keeps a saved profile or Everyone for the TV to come back to, unless it took
  a PIN to get there. TVs that the stopping Brain disconnects don't count as asleep.
  The kept viewer waits outside the room until its TV reconnects, so an offline TV shows its default.
  The legacy `POST /api/v1/devices/{device_id}/audience`
  still accepts temporary names (`viewer:<name>`). Import one explicitly to keep its progress.
- **A handoff inherits the audience.** A catch takes the TV's viewer. The phone keeps it for
  that session even past 4 AM. Browse follows the selected room. If the TV has switched viewers,
  select the session's viewer there before sending playback back.
- Guest progress can renew or end a stream reservation. It never creates a bookmark or
  history entry. Brain retains a temporary playback ID and title-free markers derived
  from the TV and, on open LAN, its network address. Deleting a profile also
  leaves title-free markers for its previous TV sessions. For 12 hours, Brain rejects
  ambiguous legacy reports even across restarts. This can include anonymous updates
  from another client at the same address. A new, identified personal play can still
  establish a lease.
- A phone sends the expected `viewer_id` with `play_media`. Brain checks the room before
  forwarding, and the TV checks it again after any pending profile switch.
- A named viewer's progress moves only their own playhead. Personal `watch_progress` events
  carry `viewer_id`. An absent viewer ID means Everyone.
- Changing the viewer advances `room_rev` and makes earlier plans stale. The first read after
  4 AM applies any reset and sends a fresh `device_list`. A one-minute sweep covers idle rooms.

## 3. Plan → Commit

| Route | What it does |
| --- | --- |
| `POST /api/v1/plans` | Preview. Reads the room, the playhead and the print's facts, but never resolves a provider or touches a screen. Returns `plan_id`, `expires_at` (120 s), `intent`, `risk`, `effects[]`, `preconditions` (`room_rev`, `playhead_epoch`, `online`) and `preview` (`lane`, `truth`, `start_secs`, `audience`, `title`). |
| `POST /api/v1/plans/{id}/commit` | Rechecks the preconditions, then dispatches and waits up to 8 s for the screen to confirm. `state` is `confirmed`, `sent_unconfirmed` or `stale`. A catch also returns its `watch` session. |
| `GET /api/v1/plans/{id}` | `planned`, `committed` or `expired`, with the stored result. A `sent_unconfirmed` commit is reconciled to `confirmed` once the TV is playing it. |

- **Intents:**
  - `catch` (`from`: the TV now playing, plus `screen` caps).
  - `throw` (`to`, and `session` or `media`, plus `start_secs`).
  - `play` (`to`, `media`, optional `start_secs`).
  - `stop` (`to`).
- **Idempotency:** an `idempotency_key` of 1–128 printable characters makes planning repeatable.
  The stored plan is looked up before the room is read, so a retry gets its plan back even after
  the TV stopped. A different payload under the same key is a `409`; reusing a key whose plan
  lapsed uncommitted is `410 {"code":"EXPIRED","state":"expired"}`. The commit must carry the
  plan's own key, or none: any other key, or a key on a plan made without one, is a `409`. A
  replayed commit returns the stored result with `"replayed": true` and runs nothing again.
- **One commit per TV at a time.** Commits to the same TV are serialized, and each rechecks
  `room_rev` against the live room inside the commit transaction. The commit lock, the transaction,
  the dispatch and its wait run as one detached task, so a request dropped at any point either never
  committed or commits, dispatches and stores its result.
- **Confirmation is exact.** A play or throw is `confirmed` only once the TV shows the planned
  title, and for a series the planned season and episode. The baseline is the room after a throw
  hands the TV its audience: a TV that reports a `playback_id` confirms only with a new one. A
  native anime franchise or work id with spine season N also confirms on the Nth part's own wire
  unit (`al:<id>` or `work:<id>`, wire season 1, the planned episode; a film part with neither),
  read from the brain's works graph at plan time.
- **Stale plans** are refused with `409 {"error","code":"STALE","state":"stale","diff":[…]}`. The
  `diff` is plain sentences, such as "Living Room is off", "Living Room changed what it is
  showing" or "The playhead moved to another screen".
- Plans belong to the principal that made them. Another caller gets `404`.
- A TV credential may plan, commit and read plans only for its own room. Another room's plan is
  `403` before ownership is looked at.
- Every reply under `/api/v1/plans*` and `/api/v1/watch*`, a `401` or `403` included, carries
  `Cache-Control: private, no-store` and `Referrer-Policy: no-referrer`.

## 4. Watch sessions

A catch creates a session at `/api/v1/watch/{sid}`. The lane comes from what the phone said it can
decode (`ScreenCaps`) and what the print is (`crates/velvet-brain/src/watch/lanes.rs`):

| Lane | When | Truth line |
| --- | --- | --- |
| `direct` | A verified, seekable MP4 whose codecs this screen decodes | "Same print" |
| `remux` | MKV or MP4 the screen can't take as a file. The video is copied into fMP4 HLS, with audio copied or turned into stereo AAC (or the Night mix) | "Same print" · "Same print · Stereo for headphones" · "Same print · Night mix" |
| `sibling` / `handoff` | Dolby Vision 5, HDR on an SDR screen, a codec/container the screen can't decode (`incompatible_media`), a browser lacking MSE/HLS (`browser_unsupported`), or a remuxable print when FFmpeg isn't installed on the brain (`ffmpeg_missing`) | "This print plays best in Infuse" (VLC off Apple) · "Needs FFmpeg on Velvet Brain · Open in Infuse" (VLC off Apple) |
| `unavailable` | The TV's source isn't one the brain owns (it never passes a client-supplied URL to ffmpeg), or its address fails the upstream check below | "This one only plays on the TV" |

A catch of an [addon relay](AIOSTREAMS.md#5-watch-here-and-handoff) uses the TV's existing
relay and takes its own hold. The phone can keep playing after the TV stops. The Brain reads
through the addon host under that addon's network settings. FFmpeg sees only the Brain's loopback
route. If the phone can't play this video, Watch Here offers the same file to an external player
without resolving another source.

**Upstream check for HTTP sources.** The Brain accepts only `http` or `https` URLs without userinfo.
An IP literal and every address a hostname resolves to must be public. If this check fails, a catch
offers no playback option and a relay returns `502` without fetching the file. For a LAN-only
library, `set_allow_private` relaxes the address check.

The `direct` lane reads the MP4 sample entry: HEVC goes direct only when it is tagged `hvc1`
(Safari won't play `hev1` as a file), and anything else is remuxed.

**Control routes** (bearer or LAN auth, owner only, `Cache-Control: private, no-store`,
`Referrer-Policy: no-referrer`):

| Route | Purpose |
| --- | --- |
| `GET /api/v1/watch/{sid}` | The session, including subtitles. This is the only call that looks subtitles up |
| `POST …/claim` | The phone's first frame is up: it takes the lease and the TV is told to pause, but only if the TV is still on that playback (or that title and episode). The first claim acts only while the unit's lease is still the one the catch was planned against (its `playback_id` and epoch): a TV that restarted it, or another screen that took it, keeps it and the claim is `409 {"code":"SUPERSEDED"}` with no write, broadcast or pause. Claims are serialized per session. A repeat claim returns the current lease while the session still holds it, and `409 {"reason":"superseded"}` once another screen took it back; it never reacquires |
| `POST …/release` | Ends the session. With `{"undo":true}` the lease goes back to the TV, which resumes |
| `POST …/handoff` | A revocable 4 h ticket that opens `/file` only, plus `infuse://`, `vlc-x-callback://` and `iina://` templates |
| `POST …/handoff/revoke` | Revokes the session's handoff tickets |
| `POST …/audio` | Switches the Night mix with `{"night":true,"position_secs":…}`. Remux lane only (`409` otherwise). On an event playlist the new mix starts at `position_secs` and the reply's `offset_secs` maps its zero |
| `POST …/resume` | `{"position_secs":…}` after a long pause. An event session that idled out restarts there and returns the new `offset_secs`; other lanes just wake up |
| `POST …/lease` | Sets the path-scoped `HttpOnly; SameSite=Strict` media cookie |
| `POST …/end` | Ends the session |

**Media routes** (`stream.mp4`, `index.m3u8`, `master.m3u8`, `init.mp4`, `seg/{n}.m4s`, `ev/{generation}/{file}`,
`file`, `subs/{file}`):

- They sit outside the bearer layer. Each needs the session capability, either the `c=` query or
  the `velvet_watch` cookie, and checks it in constant time.
- An unknown session and a wrong capability both get `404`.
- Replies carry `Cache-Control: private, no-store`, `Referrer-Policy: no-referrer` and
  `X-Content-Type-Options: nosniff`.
- Scratch reads are anchored: on Unix the brain walks root → session → generation → file with
  `openat` and `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC`, so a planted symlink at any level is refused.
  Scratch directories are private (`0700`).
- `/file` relays give up after 30 s without an upstream byte, and shutdown cancels them.

**The remux supervisor:**

- Runs at most 2 ffmpeg children brain-wide. A third request waits 2 s, then gets "busy".
- Gives each media request one 15 s startup deadline that never resets, and spawns at most one
  fresh child per request. The child runs on that same deadline, however late it got a slot (the
  slot wait spends the request's clock). A child that exits early fails the request; one that
  misses the deadline without its first media segment (an init segment alone is not enough) is
  killed, reaped and its scratch removed, and so is one a cancelled request left behind, by the
  next request once its deadline passed. A generation's directory is removed on any failure or
  cancellation before it reaches the session.
- Idle teardown parks an event session under the session's lock, and a playlist poll checks the
  park under the same lock, so no poll can slip between them and respawn ffmpeg.
- Tears a session's child down after 60 s with no media requests, checking every 5 s. A bare
  playlist poll after that returns the last playlist and never respawns. Only a segment request or
  `/resume` does.
- Stops a child with TERM, then KILL 2 s later.
- Deletes a generation's scratch when it is replaced, when its spawn fails, and when its session is
  evicted. Sweeps the scratch root (`<data_dir>/watch`) at boot and at shutdown.
- On shutdown the brain cancels every `/file` relay at once (a relay still waiting for upstream
  headers too; that wait is capped at 10 s anyway) and stops the children alongside, then drains
  connections for at most 4 s. Every connection still open after that, and any upgraded WebSocket
  once the server returns, is severed: its reads and writes fail and its task ends within 1 s.
- **Vod playlists:** for MKV with Cues, the playlist follows the keyframe grid and carries absolute
  timestamps (`-copyts`). A seek far outside what has been made respawns ffmpeg at that keyframe.
- **Event playlists:** used when there is no keyframe grid. The playlist grows from the catch point,
  and `offset_secs` (which starts at the catch point) maps its zero to title time.

## 5. Clients

- **Web remote** (`web-remote/app.js`, "Watch here"). The `Continue on this phone` row (`this
  computer` on a desktop, `this device` on a tablet) plans a catch once per playback to show the
  truth line. A tap plans again and commits. Then:
  - The now card turns into a 16:9 stage. It uses a zero-dependency sub-GOP streaming fMP4 feeder
    (`/stream.mp4` via `MediaSource` or iOS Safari `ManagedMediaSource`), falling back to native HLS
    or the direct file lane when needed.
  - The phone claims at its first frame and shows `Moved to this phone` with `Undo` for 6 s.
  - It reports progress every 10 s and on pause.
  - Chips: Sleep (Off · 15 · 30 · 45 · End of episode, or End of film), Subs, Audio (Night mix,
    disabled when the lane can't do it) and Rotate (90°). Tapping the picture plays or pauses;
    Escape leaves rotated mode.
  - While it plays here the keyboard is the player's and nothing reaches the TV: Space or K plays
    and pauses, ← and → skip 15 s, F goes full screen where it can, Escape only turns the picture
    upright, and the TV's keys (↑ ↓ Enter Backspace H T) do nothing.
  - While paused it stops polling the event playlist. On play after a pause within 15 s of the
    session's `idle_secs` it calls `/resume` with the title time, and an event segment that is gone
    (`404`) sends it through `/resume` once too.
  - A first claim refused with `SUPERSEDED` pauses here (`Playing on Living Room now`).
  - On a computer the stage widens past 768 px, leaving ~560 px under the picture so the whole
    player fits a 1280×800 screen, and gets a full-screen button that stopping leaves; on a phone
    the app stays at most 460 px wide.
  - `Send to Living Room` plans a throw from 5 s back and keeps playing until the TV confirms.
    `Open in …` asks once and lists only players for this platform (Infuse on iOS and macOS, IINA
    on macOS, VLC everywhere).
  - The room bar opens `Who’s watching?`. Older Brains retain `Tonight’s audience`.
- **TV** (`client-tv/android`). The TV uses the brain's `playback_id` as its session id, and sends
  the wire `media_id` (an anime part's own id, not its franchise) with season and episode in
  `now_playing`. Its progress is fenced with `playback_id`, `event_seq` and
  `device_id`. `play_media.start_secs` starts there with no resume prompt. `playhead_moved` pauses
  the TV when its unit moved to another screen, and `watch_progress` refreshes the shelf.
- **MCP** (`velvet-mcp`):
  - `velvet_plan` previews.
  - `velvet_commit` commits once and replays on retry.
  - `velvet_plan_status` reports where a plan stands.
  - `velvet_play_on_tv` plans and commits, and reports `confirmed` or `sent`.

## 6. Known limits

- Subtitle lookup for a session asks for English only.
- Session artwork is empty, so the phone reuses the poster it already shows.
- Sessions live in memory. A brain restart ends them, and the phone has to catch again.
- An event playlist can't seek past what ffmpeg has made yet.
