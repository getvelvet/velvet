# What Velvet means for Jellyfin users

Keep your Jellyfin server and connect its library to Velvet. Your files stay where they are, while Velvet gives you another way to browse and watch them alongside any other sources you connect.

## What you can keep

Your Jellyfin server continues to hold and manage your library. You don't need to copy the video files into Velvet or connect a paid streaming account to play that library.

## What Velvet adds

Velvet brings library sources into its source picker and ranks them for the screen's picture and sound capabilities. You can control a supported TV from your phone or use Watch Here in a browser.

Watch-state import from Jellyfin and updates back to Jellyfin are separate options you can enable. Connecting the library doesn't automatically turn both on.

## What needs setup

Run the Velvet Brain on a computer that stays on and can reach your Jellyfin server. For a publicly reachable server, add a Jellyfin connection under **Media Servers** in Velvet's setup page. For a server on your home network, use `velvet-brain adapter add` on the Brain computer and explicitly allow private-network access there. Enter credentials directly into Velvet, sync the library, then connect a supported screen.

The Jellyfin server still needs to be available when Velvet reads its library or plays a file.

## What to know before switching

This connection provides library playback and optional watch-state sharing. It doesn't bring every Jellyfin feature or account setting into Velvet.

Velvet plays the original video without converting it for an incompatible screen. If you depend on Jellyfin converting a file for a particular device, try that file in Velvet before changing your everyday setup.

[Install Velvet](https://getvelvet.tv/#install) · [Supported screens](../COMPATIBILITY.md#tv-hardware) · [Other setups](../FOR-YOUR-SETUP.md)
