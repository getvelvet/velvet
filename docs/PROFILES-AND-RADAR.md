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

**Everyone** keeps the household history. The phone uses Everyone without a
selected TV. Each named profile keeps its own progress, Saved titles, Radar,
preferences and remembered prints across renames and restarts. Deleting it
removes that data and leaves media intact. **Guest night** leaves history
unchanged and turns off Saved and Radar.

After Guest playback or profile deletion, Brain keeps temporary markers
without the title or viewer. They keep late updates out of someone else’s
history after a restart. If older TVs share an address and send progress
without any IDs, Brain may skip those updates for up to 12 hours. Updating
the TV apps lets Brain tell the sessions apart.

Profiles have no PIN, parental controls or access restrictions. Anyone with
access to the remote can switch viewers. Libraries and provider accounts are
shared. Optional watch-state sync with Jellyfin or Plex applies to Everyone only.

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

## Follow a release

Open **Release Radar** on a title (**Radar** on TV). Both options save the
title. **Save** alone never starts monitoring.

- **Watch for a copy** follows one movie or episode. Pick an episode on the
  phone or let Velvet select the next unwatched one when monitoring starts.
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

Only confirmed matches for this viewer and TV appear in **Newly Ready** on
Home. Open an episode to pick up where you left off in that episode. A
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
