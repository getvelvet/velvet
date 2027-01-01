# What Velvet means for local library and WebDAV users

Velvet can play the movie and series files you already have. Connect folders your home computer can read, or a WebDAV library, and browse them from supported TVs and your phone. A streaming account isn't required for those files.

## What you can keep

Keep your existing storage and video files. Local folders can live on Linux, macOS, or Windows. A network share needs to be mounted where the Brain can read it; a WebDAV connection uses the server's address and credentials.

## What Velvet adds

Velvet indexes your files into a unified **Library** section on supported TVs and your Phone Remote, sorted by recently added or A–Z and filterable by Movies, TV Shows, and Anime. Home videos and clips stay apart under **Collections**, and any library can have a tab of its own. When no streaming provider is configured, TVs and the Phone Remote open straight into your Library. Libraries can also sit beside other sources (where local copies are preferred automatically during playback), and Velvet keeps viewing progress across connected screens. Your phone can control the TV or play through Watch Here.

## Name your files

Velvet reads names the way Kodi, Jellyfin and Plex do, so a library made for one of them usually works as it is. Pick the kind that fits when you add a folder:

| Kind | For |
| --- | --- |
| Movies | Films |
| Series | TV shows |
| Anime | Anime, including files numbered without a season |
| Mixed | Films and shows in one folder |
| Videos | Home videos, clips, lectures, concerts: anything that isn't a film or show |

**Movies.** Put the title and year in the name, in a folder of its own or not:

```text
Movies/
  Dune (2021)/
    Dune (2021).mkv
    Dune (2021).en.srt
  Heat (1995).mkv
```

**Series.** One folder per show, with the season and episode in each file's name. In a season folder the episode number is enough:

```text
Shows/
  Severance (2022)/
    Season 1/
      Severance S01E01.mkv
      Severance S01E02E03.mkv     two episodes in one file
      04.mkv
    Specials/
      Severance S00E01.mkv
```

**Anime.** The same, or a running number after a dash: `[Group] One Piece - 1001.mkv`.

If Velvet picks the wrong title, add its TMDb or IMDb number to the file or folder name, as in `Dune (2021) {tmdb-438631}` or `{imdb-tt1160419}`. `[tmdbid-438631]` and `[imdbid-tt1160419]` work too. You can also correct a file by hand in setup.

Files in a Series or Anime library that have no episode number can't be listed in a show. Two or more of them in the same folder share one card with the folder's name, both with your shows and under Collections. Give them episode numbers if they are episodes, or move them to a Videos library if they aren't.

### Home videos and clips

Add a folder with the kind **Videos**. Nothing in it is looked up online, whatever the files are called. Each folder at the top is one card, including everything in its subfolders, and opens as a list you can sort by name or date:

```text
Home videos/
  Italy 2024/
    folder.jpg                    the card's picture (or poster.jpg, cover.jpg)
    Arrival.mp4
    Arrival.jpg                   this video's picture
    Rome/Colosseum.mp4
  First steps.mp4                 a card of its own
```

Files smaller than 1 MB are skipped. Each video keeps its place and its watched mark. They are under **Collections** in your Library, not among your films.

### Extras

Put bonus videos in a folder next to the film or show they belong to. Velvet lists them on that title's page under **Extras**, and never as titles of their own:

```text
Movies/
  Dune (2021)/
    Dune (2021).mkv
    Extras/Making of.mkv
    Deleted Scenes/Arrakis.mkv
```

The folder can be called `Extras`, `Featurettes`, `Deleted Scenes`, `Behind The Scenes`, `Interviews`, `Scenes`, `Shorts` or `Trailers`. Extras in a season's folder are listed with the show. They need a folder that belongs to one title: with several different films in the same folder, Velvet can't tell whose extras they are and shows none. An extra follows the age rating of its title. Subtitles inside the video work; separate subtitle files next to an extra don't yet.

### Give a library its own tab

Turn on **Show as own Library tab** on a library's card in setup. Its titles are then only in that tab, and leave All, Movies, TV Shows and Anime. That suits a shelf you want kept apart, like concerts or the children's films.

Libraries of a Jellyfin or Plex server can have one too, under **Media Servers** in setup. For a server on your home network, name them on the Brain computer instead, in `secrets.toml`:

```toml
[adapters.den-jellyfin]
tab_libraries = ["Home Videos", "Concerts"]
```

In `velvet.toml` the setting for a folder is `own_tab = true`, and the kind is `kind = "videos"`.

The Phone Remote shows own tabs, Collections and extras today. TVs don't have them yet.

## What needs setup

Install the Brain on a computer that stays on. Add a local library through setup, or connect a WebDAV server. Give the Brain permission to read the files, check that the drive or server is available, then scan the library and connect a screen.

A WebDAV server on your home network needs host-side setup through `velvet-brain adapter add`, with private-network access explicitly enabled. Publicly reachable servers can be added under **Media Servers** on the setup page.

For a USB drive or removable volume, use Velvet's removable-library settings so a disconnected drive is handled deliberately.

## What to know before switching

Storage still needs to be connected and reachable when you play. Velvet doesn't manage downloads or organize files through Radarr or Sonarr. To stream from an existing Usenet setup, see [AIOStreams](AIOSTREAMS.md).

Video stays in its original format, so each screen needs to support it. Watch Here can adapt audio for browser playback, but it doesn't convert unsupported video. WebDAV watch progress stays in Velvet; Velvet doesn't send watched status back to the WebDAV server.

[Install Velvet](https://getvelvet.tv/#install) · [Library setup reference](../AGENT-SETUP.md#local-library-setup-endpoints) · [Other setups](../FOR-YOUR-SETUP.md)
