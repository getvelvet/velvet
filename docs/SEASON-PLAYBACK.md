# Whole-season playback · #32

A viewer choosing episode 4 should know how far this print goes, what Velvet has
checked on this screen and how to change it. An ordinary play must still work
when the provider knows nothing about a pack.

## Contract

* Plan the requested season of a series or one canonical anime cour, default
  cut. Count aired units independently of the run starting at the requested
  episode. Exclude future units. An unknown schedule, partial inventory,
  ambiguous numbering or a file spanning episodes cannot prove full coverage.
* Read only local schedule, file and device facts plus bounded WIT v2
  `inspect` results for current torrent candidates. A filename, account listing
  or cache hit alone cannot prove playability. Do not mint links, change accounts
  or fetch one episode at a time. Keep opaque streams on their existing route.
* Use Goose for compatibility and quality. Break ties using trustworthy
  continuity. A confirmed choice can win a quality tie against an addon,
  including a paid source. Keep an owned local or media-server top choice.
  Preserve manual picks, vetoes, explicit clears, existing bindings
  and the original order when nothing distinguishes the choices.
* Remember a print only after Brain accepts a measured, sustained, clean outcome
  for a matching server playback. Compare the supplier, hash, normalized full
  path, length and any established file identity. For an unordered inventory
  `path_only` marks a local pin key, never a torrent index. Newer choices,
  changed inventory and stale outcomes must fail closed.
* Keep the existing pin APIs and one-use credits handoff. A clear persists as
  an opt-out across restart and leaves resume bindings intact. A defect follows
  the exact bytes until forgiven. Transport errors do not quarantine a file.
* Share the read-only result with Choose Source and remote Diagnostics. Keep raw
  paths, links, hashes, device names and supplier details out of the summary.
  [Release Radar](PROFILES-AND-RADAR.md) separately checks for a complete
  season. The aired run in Choose Source can end before the season finale.

## Viewer path

| Before | Now | Why |
| --- | --- | --- |
| The source list described this episode. | [Choose Source on TV](images/season-tv.png) follows focus with the aired run, next gap or veto and track confidence. | From E2, E2–E5 covers four of the five aired episodes. E6 is still unaired. |
| A later play could select a different pack. | The TV and phone show Remembered only for a matching offer. Choose another source to switch after a verified clean play. | A release group alone cannot identify bytes. |
| Inspecting a saved choice required pin APIs. | Hold OK on TV or use [Forget print on the remote](images/season-forget.png). Diagnostics also lists saved choices. | The screen shows the opt-out. A stale clear cannot delete a newer choice. |

An explicit clear turns off automatic remembering for the work and cut until
another explicit pin. Each viewer has one active choice per work and cut. A series
can have several seasons, but starting another season won't silently replace
that choice. A verified manual switch can replace it. Existing resumes still
address their original files. Balanced and Flexible can fill gaps for Radar.
Neither relaxes the file identity checks for a remembered print.

The phone includes the original stream ID for a unique choice. Current TV apps
prefer the separate `season_pick` and must find one matching row on a fresh
resolve. A v0.1.2 TV can use the original ID. If two rows share it, the phone
withholds that ambiguous ID and the older TV asks the viewer to choose again.
Update the TV app alongside Brain to get exact confirmation and learning.
Watch Here uses its own ordering and selector without TV pin claims.

## Evidence and limits

* After the normal gather, consider the first 32 candidates, at most three
  distinct eligible packs, 200 units and 256 files per inventory. Reserve
  interactive provider capacity. Share up to 48 inspections across requests
  with three workers, 600 ms to acquire budget and a 2 s overall deadline.
  Complete ready lists live for five minutes, other answers for 20 seconds.
  Invalidation cancels outstanding reads. Interactive planning waits up to
  25 ms for inventory, explicit picker work up to 650 ms, plus 45 ms for
  local work. A timeout leaves the original ranking intact.
* Use cached season dates or a mapped cour schedule. Partial, unavailable or
  unsupported WIT v2 inspection can leave files unknown. A saved selection
  during an outage still requires exact confirmation. The model's OK count
  requires attributable file evidence. A path-only file may lack a matching
  probe and contribute no report even when its pack is remembered.
* A missing air date doesn't change an existing file's identity. A saved
  combined file can cover either of its original units on an exact match.
  Neither case creates a newly learned mapping or adds to the aired run.
  On unordered components the provider can confirm the full path and length
  without the old torrent index. Conflicting indices or provider IDs still
  rule out a match. Episode ranking outside the planner no longer gets a
  whole-pack boost from a hash alone.
* `BrainState::cached_season_plan` returns a recent decision for the same
  request and screen. `GET /api/v1/season-plans` reads redacted summaries
  (eight recent decisions for 20 seconds, up to 16 saved revisions). Neither
  starts a resolve. Reuse these for future read-only consumers.
* The existing sustained threshold normally requires 90 seconds. Learning
  also requires a measurement of at least 15 seconds, a claimed playback and
  a clean outcome. A legacy OK can still affect scoring. Android counts
  progress only while the expected item is visible and playing. The LAN
  heartbeat has no role in eligibility.
* An inspection of a complete pack stays fresh for five minutes. A playback
  proof lasts up to five minutes from resolution. Both must still be current
  when the report arrives. A long pause, eviction or newer play can therefore
  leave a successful play unremembered. An expired learning-only choice can
  still start ordinary playback, even after a restart, if its provider
  generation still matches. After changing account settings, reopen Sources.
  A list opened after a settings change can also need refreshing after a
  restart. Exact choices always need a current offer.
* Android discards season offers for Play Next after four minutes. A long
  pause never triggers repeated background searches. If Brain rejects an
  episode choice, Android refreshes the picker for that episode and waits for
  the viewer. On webOS, reopen Sources to choose again.

## Reproduce

Use the repository toolchain and run each command separately from the root.

```sh
bash plugins/build.sh
cargo test --locked -p velvet-db stamped_pre_season
VELVET_REQUIRE_PLUGINS=1 cargo test --locked -p velvet-brain --test integration season_e2e:: -- --nocapture
VELVET_REQUIRE_PLUGINS=1 cargo test --workspace --locked
./scripts/verify.sh --tier1
```

On macOS arm64 against merged master `0f24f32`, all five commands exited 0.
The [20 router cases](../crates/velvet-brain/tests/integration/season_e2e.rs)
use a local synthetic supplier and a compiled WIT v2 component. With inventory
blocked, six candidates returned in 37.3 ms. Eight concurrent repeats took
37.8 ms collectively. One scrape, one inspection, zero provider resolves,
links or mutations. An actual play took 4.1 ms with one resolve and one link.
The credits fixture created one staged link and none on confirmation or replay.
These timings describe one local run.

The upgrade regression failed before the epoch bump with a missing
`print_choices` table. It stamps the old schema with 0x5605 and its actual
cookie, checks the migration sentinels and snapshot, then verifies
0x5606 pin reads, clear, reopen and the archived binding. Only synthetic data
was used. Older builds reject 0x5606. Retain the pre-upgrade snapshot.

* Strict Rust ran 1,385 tests successfully, including 76 Brain integration
  tests and 190 DB tests. The live scraper and timing benchmark were ignored.
  Tier 1 first exited 101 on a Watch Here FFmpeg child-count assertion.
  The isolated test, strict suite and full Tier 1 rerun passed. Two unrelated
  Windows installer checks skipped without PowerShell.
* Brain build, contracts, hygiene, formatting, Clippy, Zig (39), webOS (63),
  remote (155), Android armv7 and arm64 JNI checks, Android debug tests
  (642 including Robolectric), release assembly and release lint all exited 0.
  Lint reported 25 warnings. Android exercised a long stall, suppression,
  seek and real progress through the merged buffer and outcome callbacks.
* Reviewed seven synthetic Chrome captures with the webOS Zig core at
  1920×1080 and phone remote at 390×844. The TV footer fit below the list.
  The 44 px Forget control restored focus to the first row and Escape to the
  episode. No new motion or sound. No physical TV, screen reader, live
  account, companion provider suite, Linux EGL or unpublished relay changes.
