# Household profiles and Release Radar

Two people can follow the same show at different points. A copy that suits
one TV may still be waiting for a match on another.

## Choose a viewer

1. Tap the room and viewer on the phone remote. In **Who’s watching?**, choose
   **Add profile**. To keep an old viewer’s progress, import their name under
   **From this phone**.
2. Select the viewer on the phone or open **Watching** in the TV menu.
   During playback, choose **Cancel** or **Stop and switch**. Progress stays
   with the original viewer.
3. Use **Edit** on the phone to set languages, anime audio and source matching.
   **Make default** sets the viewer this TV returns to after sleep or at 4 AM
   on Brain’s clock. If a title is playing or paused at 4 AM, the TV waits
   until playback ends. Each TV starts with **Everyone**.

Restarting or updating Brain keeps the viewer you chose on a TV until 4 AM.
The TV gets that viewer back when it reconnects. While it is off, the phone
shows the TV’s default. After a restart Brain no longer knows that a title was
playing, so if 4 AM has passed the TV goes back to its default, even in the
middle of a title. Changing the TV’s default while it is off also ends the
earlier choice.

Guest night, a profile with its own PIN, and anything that took the Guardian
PIN to loosen the limits of a TV with a Kids default go back to that TV’s
default instead.

**Without a TV.** When no TV is online, **Who’s watching?** switches only the
browser you are using: Browse, Search and **Watch Here**. It remembers the
choice and uses it again whenever no TV is online. Guest night and profiles
with their own PIN last until you close the tab. Until you choose someone, a
TV that is asleep still lends the browser its default viewer.

PINs do less in a browser than on a TV:

- **A profile with its own PIN stays locked.** Brain checks the PIN itself. No
  browser or app can switch to that profile without it. After a Brain restart
  you enter it again. While a TV is on that profile, phones following the TV
  see it too.
- **A Kids profile is a setting, not a lock.** The phone remote asks for the
  Guardian PIN before leaving it. But on an open network Brain can’t hold a
  browser to a Kids profile the way it holds a TV. Another browser or a
  private window starts as **Everyone**, without a PIN.

To keep someone out of a profile, give that profile a PIN.

**Everyone** keeps the household history. Each named profile keeps its own progress, Saved titles, Radar,
preferences and remembered prints across renames and restarts. Deleting it
removes that data and leaves media intact. **Guest night** leaves history
unchanged and turns off Saved and Radar.

After Guest playback or profile deletion, Brain keeps temporary markers
without the title or viewer. They keep late updates out of someone else’s
history after a restart. If older TVs share an address and send progress
without any IDs, Brain may skip those updates for up to 12 hours. Updating
the TV apps lets Brain tell the sessions apart.

Optional watch-state sync with Jellyfin or Plex applies to Everyone only.

### Kids profiles, maturity ceilings and PINs

On the phone remote, open **Who’s watching?** and tap **Edit** next to a name.

- **Kids profile & maturity ceiling.** A new **Kids profile** starts at
  **PG / TV-PG**. You can set any named profile’s ceiling to Unrestricted,
  **G / TV-Y / TV-G**, **TV-Y7 (7+)**, **PG / TV-PG**, **PG-13 / TV-14**, or
  **R / TV-MA**. Brain uses ratings from the catalog, Jellyfin, Plex, and local
  `.nfo` files.
- **Unrated titles.** Kids profiles default to **Only in allowed libraries**.
  With **All libraries**, unrated titles stay hidden. To show unrated videos
  from a family library, choose **Libraries → Only selected libraries** and
  select that library. You can also set **Unrated titles** to **Allow** or
  **Hide all**.
- **Sources & libraries.** To keep a viewer inside the libraries you picked,
  turn off **Allow external streaming & search**.
  Velvet still syncs Jellyfin libraries hidden from **My Media**. To hide one
  from a viewer, leave it off that profile’s list of allowed libraries.
- **Guardian PIN.** Edit **Everyone** and set a 4–6 digit **Parental PIN
  (Guardian lock)**. Brain asks for it before switching from a restricted
  profile to **Everyone**, **Guest night**, or another unprotected profile.
  It also protects profile edits, TV defaults, and Brain setup. After first-run
  setup, setting the first Guardian PIN takes a setup token: run
  `velvet-brain setup-url` on the Brain computer and open the link on your
  phone. With `require_auth` on, a paired phone can set it without one. The PIN
  is an extra lock on Brain setup and never replaces the setup token.
- **Profile PIN.** Save a non-kids profile first, then reopen **Edit** on the
  phone to set its own 4–6 digit PIN. Switching into that profile uses its PIN
  even when leaving a kids profile. Turning on **Kids profile** removes the
  profile’s own PIN when you save.

Brain enforces maturity ceilings, unrated rules, library allow-lists, and PIN
checks server-side across TV and `/remote` on every shelf, search, title detail,
source lookup, playback, and Watch Here request. Blocked titles stay out of
browsing and show a calm notice if opened directly. Repeated wrong PINs trigger
a timed lockout with a countdown. On the phone remote, unlocking parental
controls keeps a short-lived session token in memory and `sessionStorage` only
(never `localStorage`), and **Lock parental controls** revokes it immediately.
On TV, the on-screen PIN pad accepts both D-pad navigation and numeric remote
keys without exposing PIN digits in logs or responses.

<details>
<summary>Upgrading from Tonight’s audience</summary>

When you upgrade from v0.2.0, Brain takes a snapshot of the existing
database before it moves your data. The household’s Saved titles, history
and remembered prints stay with **Everyone**. Import a name to bring that
viewer’s own bookmarks across.

In this example, Alex and Morgan have already moved to Brain. Robin is
still saved on the phone. Tap **Import Robin** to keep Robin’s progress
when you switch between screens. If that name is already in use, choose a
new profile name during import.

| Earlier remote | Who’s watching? |
| --- | --- |
| ![Temporary names saved on the phone](images/viewer-legacy.png) | ![Two profiles and the option to import Robin](images/viewer-import.png) |

</details>

<details>
<summary>Upgrading from v0.3.0 profiles</summary>

Before upgrading a v0.3.0 database (schema `0x5608` to `0x5609`), Brain saves
`velvet.db.pre-5608` in the data directory. If there’s a write-ahead log,
Brain saves it alongside the snapshot as `velvet.db.pre-5608-wal`.
Existing profiles, watch history, Saved titles, Radar requests, and room
defaults carry over unchanged with unrestricted defaults and no PINs until you
turn them on.

Let the first automatic scan of local libraries and connected servers
(Jellyfin, Plex, and WebDAV) finish before relying on rating or library
limits. Brain collects ratings and library membership during that pass.

Update the TV apps before setting PINs. Older versions still respect maturity
ceilings and source rules, but a switch that needs a PIN will fail on a TV
without the PIN pad. You can still switch that TV from the phone remote.

To return to v0.3.0, stop Brain. Move `velvet.db` and any `velvet.db-wal` and
`velvet.db-shm` files out of the data directory together. Copy
`velvet.db.pre-5608` to `velvet.db` and, if present, `velvet.db.pre-5608-wal`
to `velvet.db-wal`. Then start v0.3.0. The snapshot only includes changes
made before the upgrade.

</details>

## Follow a release

Open **Release Radar** on a title (**Radar** on TV). Both options save the
title. **Save** alone never starts monitoring.

- **Watch for a copy** follows one movie or episode. Pick an episode on the
  phone or let Velvet select the next unwatched one when monitoring starts.
  If a copy is already playable, Velvet saves the title and tells you it’s
  **Already available** instead of starting a monitor with nothing to wait
  for.
- **Wait for full season** follows the selected season or anime cour. Velvet
  needs evidence that the run has ended and every episode has aired.

| Source matching | What counts for a season |
| --- | --- |
| Exact | One consistent release with confirmed compatibility throughout. |
| Balanced (default) | Prefer one release. Fill gaps with compatible copies in the same quality tier. |
| Flexible | Allow quality to vary between episodes. Known playback or language conflicts still rule a copy out. |

Source matching also affects automatic playback and Play Next. If **Exact**
can’t confirm a match, use **Choose Source** to pick a copy yourself.
Velvet checks a remembered print first and skips copies with known playback
defects. When you use **Watch Here**, your browser still has to be able to
play the file.

If a library refresh fails while reading the catalog, **Choose Source** may
offer the last known copy with a warning when there’s nothing else to try.
Brain must have synced that library since startup and confirmed it’s still
talking to the same server. Automatic playback and Radar wait for a
successful refresh.

Check the title or **Saved** for progress. **Likely** means Velvet inferred
some details, for example from other episodes in the same release.
**Confirmed** requires measured picture and track evidence for every file.
When two plans meet your matching setting, Velvet favors a confirmed plan
over one with inferred details. Among equally reliable plans it favors a
single release.

Source matching decides which matches arrive as **Newly Ready** in **Saved**
for this viewer and TV. **Exact** needs a **Confirmed** match. **Balanced** and
**Flexible** also accept a **Likely** one. Arrivals move the title out of the
Radar waiting room and into **Saved**, and it stays there if a later check
goes stale or the TV is offline.

Some sources can’t be verified automatically. Those arrive one step
earlier as **Source found**: a cached copy turned up, or the release date
passed and it’s time to look. Use **Choose Source** to play it. If Velvet
later verifies the same title, it arrives again as **Ready** unless you’ve
already played it.

How far Radar gets on its own depends on what the household has connected.
The Release Radar panel on the phone shows which applies to you.

| Coverage | Sources | What Radar does |
| --- | --- | --- |
| Confirms | Owned libraries (local, Jellyfin, Plex) and WebDAV | Measures the actual files, so matches can reach **Confirmed**. |
| Detects | TorBox and Premiumize | Sees cached copies without fetching them (reporting **Source found**, or **Likely** on Balanced/Flexible when TorBox exposes clean release details). |
| Reminds | Real-Debrid, AIOStreams and Usenet | Can’t check availability in the background. Radar reminds you when the release is out. |

Open an episode to pick up where you left off in that episode. A
whole season opens at its first unwatched episode, or episode one if
you’ve finished the season. Your latest bookmark in another season stays
in **Continue Watching**.

To clear an arrival, dismiss it or watch for at least 30 seconds across
progress updates. Pausing or seeking ahead doesn’t count toward that time.
Older TV apps can take longer to clear an arrival. Stopping monitoring
keeps the title in Saved. Removing it from Saved stops monitoring.

<details>
<summary>Following a season on the phone</summary>

Choose a season under **Episodes**. Open **Release Radar** to check
which season you’re following and see when Velvet last checked it.

| Earlier remote | Choose what to follow | Season ready |
| --- | --- | --- |
| ![Series page with Save and the episode list](images/radar-before.png) | ![Radar offers the next unwatched episode or all of season two](images/radar-choice.png) | ![All 12 episodes confirmed with English audio](images/radar-ready.png) |

</details>

## What Velvet checks

Brain checks indexed local and media-server files. With supported scrapers
and providers enabled, it can also send title queries, check cache status and
inspect existing file lists. Radar never orders a download, starts a paid
grab, generates playback links or runs AIOStreams automatically.

A cache hit alone can tell you a copy exists. A brand-new provider file
can stay at **Source found** until Velvet learns enough about its picture and
tracks. A file list can prove that a season has 12 episodes without
proving all 12 will play. Indexed files and previous playback checks
can supply that extra evidence.

Brain waits during playback and normally retries after six hours, then daily
after four misses. A ready result older than seven hours needs a fresh check.
A library change or a new TV can trigger an earlier check against the local
index and cached schedule. It leaves the next provider check in place. If
a provider reports that a copy is gone, Velvet withdraws matches that used it.
On restart, Brain rechecks previous matches and keeps your dismissals.
Without a TV, compatibility stays unconfirmed. Playback checks the current
offer again. [Remembered prints](SEASON-PLAYBACK.md) require a clean play.

For a local comparison, `GET /api/v1/radar/measurements` counts the current
viewer’s fresh checks on the selected TV. It reports confirmed, likely and
unavailable matches for each setting, split into movies, single episodes and
whole seasons. All three settings use the same evidence. The comparison
makes no extra provider requests and sends no analytics. The counts exclude
local refreshes and incomplete provider checks, including rate limits.
They measure availability. They can’t tell you how many plays succeeded.

## Verify a change

Use [source fixtures](../crates/velvet-brain/src/season/radar/tests.rs) to check
missing episodes, mixed quality, track conflicts and stale files. On
[physical TVs](HARDWARE-VERIFICATION.md), switch between two viewers, check
the default after sleep and [hand playback to a phone](HANDOFF.md). Verify
the original viewer keeps progress, then play a confirmed arrival and check
the actual picture, audio, subtitles and episode transition on each target.
