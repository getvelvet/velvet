# Play Usenet streams through AIOStreams

Already watch through AIOStreams? Keep your provider and indexer there. In
**Services**, choose **AIOStreams**. Its built-in engine fetches the articles,
unpacks the video and serves it to Velvet. The separate **NNTP** service sends
an NZB description that Velvet can't play. You don't need a second debrid
account in Velvet for this path.

**Check your quota first.** Adding the addon or running a probe can count as
an indexer search. Starting a video, including through automatic play, can
spend a grab and provider bandwidth even if the file is incomplete. A ready
marker comes from the addon. It can't guarantee that your provider still
has every part. If this setup already works in another player, skip the
extra test there.

## Connect the addon

For Velvet's catalog and search, connect TMDb in setup. If you're adding a
playback source to an existing Velvet setup, keep the catalog you have.

1. In your own AIOStreams instance, check **Dashboard → Engine → Providers**,
   add the **AIOStreams** service to your configuration and connect your
   indexer. See the [AIOStreams Usenet guide](https://aiostreams.org/guides/usenet/)
   for the provider and indexer steps. Keep the torrent engine off if you
   only want Usenet.
2. Copy your configured addon's install link. **Keep it private.** It can
   contain account details. Paste it directly into Velvet, never into chat,
   a bug report or a shell command.
3. For a public HTTPS address, run `velvet-brain setup-url` on the Brain
   computer. Open the private page, choose **Stream Sources → Add addon**,
   paste the link and choose **Save & Verify**. When first-time setup
   finishes, Velvet locks settings again. You can start watching.
4. For an instance on your home network, localhost or Tailscale, use the
   following command on the Brain computer **instead of step 3**. Paste the
   link at the hidden prompt. Use the actual HTTP or HTTPS link for a local
   instance. Velvet treats `stremio://` as HTTPS.

   ```sh
   velvet-brain addon add aiostreams --allow-private-network
   ```

   Use an id you haven't already assigned. Adding the same id again replaces
   its settings. For a slow search, repeat the command with the same flags
   and `--timeout-ms 15000`. Inside a container, localhost means the container
   itself.

If setup still asks for a playback provider, the sample search might not
have found a video link. You can still try a title. If this addon was
installed before playback detection, add it again with the same id on the
Brain computer. See [setup detection](../PLUGINS.md#behaviour) for manual
configuration.

## Try one title

Pick a small 1080p video you're allowed to play that you know works with this
setup. Use **Choose Source** to select the AIOStreams result yourself. This
also works when the addon hasn't marked the result as ready for automatic play.

- Check that the picture and audio start. Note roughly how long it took.
- Jump to the middle and near the end. Check that playback resumes in sync.
  Stop partway through and check that Velvet offers to resume.
- If you have a phone handy, try **Watch Here** and send playback back to
  the TV. If the file has subtitles, check them on both screens. Browser
  video support varies, so start with H.264 and AAC if possible.

If something fails, report the Velvet and AIOStreams versions, device and OS,
the step that failed, the error code and whether the same source normally
works elsewhere. File type, codec and rough size help. **Leave out titles,
links, account details, screenshots of setup and raw logs.** One example is
enough. Repeated retries can use more quota.

## If you get stuck

Open **Diagnostics → Stream sources** in the remote for the latest link
result. On the Brain computer, `velvet-brain doctor` can show recent errors
while the Brain is running. Neither check contacts the addon.

“Video link resolved” (`RESOLVED` in `doctor --json`) means the Brain found
a source. Only the player can tell you whether it decoded the video.
Use `velvet-brain doctor --probe` for a fresh manifest check and a sample
search. The probe doesn't start a video, but the search can use quota.

| What you see | What to check |
| --- | --- |
| No streams, or only NZB results | Check the indexer and select **AIOStreams** in **Services**. A playable result needs a video link and a known size. |
| A login warning | Enable AIOStreams' proxy for that service so it serves the video itself. |
| `ADDON_BASE_URL_MISMATCH` | Make the scheme, hostname and port of the install link match AIOStreams' `BASE_URL`. The Brain needs to reach that address too. |
| `ADDON_NOT_READY` | Give the engine time to prepare the file or pick another source. |
| `ADDON_SOURCE_GONE` | The file may be missing or incomplete. Pick another result. |
| `ADDON_RATE_LIMITED` or `ADDON_RETRY_PAUSED` | Wait a few minutes before trying again. |
| `ADDON_STREAM_UNSUPPORTED` | Choose a seekable video. A proxy between the Brain and AIOStreams must preserve byte ranges. |
| `ADDON_P2P_REFUSED` | Choose a Usenet result. This link would use the addon's torrent engine. |

If you run the server, keep `TORRENT_ENGINE=false` to rule out its own
torrent downloads. Velvet can recognize some torrent links, but a proxy can
hide what a link does. AIOStreams' optional `PROVIDE_STREAM_DATA` setting can
help Velvet recognize a source and its cache status. If you enable it, limit
the extra metadata to trusted clients such as the Brain. See the
[AIOStreams settings](https://aiostreams.org/configuration/environment-variables/).

[Stremio addons](STREMIO.md) · [Technical details](../AIOSTREAMS.md) · [Other setups](../FOR-YOUR-SETUP.md)
