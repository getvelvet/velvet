# What Velvet means for local library and WebDAV users

Velvet can play the movie and series files you already have. Connect folders your home computer can read, or a WebDAV library, and browse them from supported TVs and your phone. A streaming account isn't required for those files.

## What you can keep

Keep your existing storage and video files. Local folders can live on Linux, macOS, or Windows. A network share needs to be mounted where the Brain can read it; a WebDAV connection uses the server's address and credentials.

## What Velvet adds

Velvet indexes your files into a unified **Library** section on supported TVs and your Phone Remote, sorted by recently added or A–Z and filterable by Movies, TV Shows, and Anime. When no streaming provider is configured, TVs and the Phone Remote open straight into your Library. Libraries can also sit beside other sources (where local copies are preferred automatically during playback), and Velvet keeps viewing progress across connected screens. Your phone can control the TV or play through Watch Here.

## What needs setup

Install the Brain on a computer that stays on. Add a local library through setup, or connect a WebDAV server. Give the Brain permission to read the files, check that the drive or server is available, then scan the library and connect a screen.

A WebDAV server on your home network needs host-side setup through `velvet-brain adapter add`, with private-network access explicitly enabled. Publicly reachable servers can be added under **Media Servers** on the setup page.

For a USB drive or removable volume, use Velvet's removable-library settings so a disconnected drive is handled deliberately.

## What to know before switching

Storage still needs to be connected and reachable when you play. Velvet doesn't manage downloads or organize files through Radarr or Sonarr. To stream from an existing Usenet setup, see [AIOStreams](AIOSTREAMS.md).

Video stays in its original format, so each screen needs to support it. Watch Here can adapt audio for browser playback, but it doesn't convert unsupported video. WebDAV watch progress stays in Velvet; Velvet doesn't send watched status back to the WebDAV server.

[Install Velvet](https://getvelvet.tv/#install) · [Library setup reference](../AGENT-SETUP.md#local-library-setup-endpoints) · [Other setups](../FOR-YOUR-SETUP.md)
