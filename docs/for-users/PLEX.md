# What Velvet means for Plex users

Connect your Plex server to Velvet and keep your existing library in place. Velvet can show those files alongside local folders and other connected sources, with one place to choose what to watch.

## What you can keep

Keep the Plex server that manages your files. You don't need to move the library or add a streaming provider to watch it through Velvet.

## What Velvet adds

Velvet ranks available versions for your TV and sound setup. The Phone Remote lets you search, control playback, and watch in a phone or laptop browser.

**Other Videos** libraries are kept apart from your films. Each folder in them is one card under **Collections**, and opens as a list of its videos.

You can opt into importing watch state from Plex and sending Velvet playback updates back to Plex. Those are separate settings, so you can choose which direction you want.

## What needs setup

Install the Velvet Brain on an always-on computer that can reach your Plex server. For a publicly reachable server, add the Plex connection and its server token under **Media Servers** in Velvet's private setup page. For a server on your home network, use `velvet-brain adapter add` on the Brain computer and explicitly allow private-network access there. Then sync the library and connect a screen.

Your Plex server remains part of the playback path and needs to stay available. Velvet doesn't copy its library into a new video store.

## What to know before switching

The connection covers your server library and optional watch-state sharing. It doesn't reproduce every Plex feature, service, or account setting.

Velvet doesn't ask Plex to convert video for an unsupported screen. Check a few representative files on each device, especially if your current playback depends on that conversion. Watching away from home also needs a working connection to your home Brain, such as Tailscale.

[Install Velvet](https://getvelvet.tv/#install) · [Away from home](https://getvelvet.tv/away) · [Other setups](../FOR-YOUR-SETUP.md)
