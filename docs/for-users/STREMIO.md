# What Velvet means for Stremio users

You can bring compatible Stremio stream and subtitle addons into Velvet. Set them up on your home computer, then use Velvet to browse and watch on your supported TVs and in your phone browser.

## What you can keep

Velvet accepts custom addon links, including AIOStreams, Comet, MediaFusion, and Torrentio configurations. Support depends on what the addon returns; a working Stremio addon isn't a promise of full compatibility with Velvet.

## What Velvet adds

Your Velvet Brain handles source discovery and ranks versions for each TV's picture and sound capabilities. Your phone can control the TV, enter search text, or play through Watch Here. Velvet keeps its own viewing progress across connected screens.

## What needs setup

Install the Brain on a computer that stays on. Open Velvet's private setup page and add your compatible addon under **Stream Sources** — or click **Import from AIOManager** to pull your stream and subtitle addons in one step with your AIOManager URL and account API key. Velvet previews what it can use, skips catalog-only and disabled entries by default, and never stores your AIOManager API key. Connect a TV or open the Phone Remote.

An addon that returns video links uses the account you set up with it. For Usenet, follow the [AIOStreams setup and playback check](AIOSTREAMS.md). Choose the **AIOStreams** service so the addon serves the video. The **NNTP** option alone sends an NZB that Velvet can’t play.

An addon that returns torrent hashes needs a compatible playback provider configured in Velvet as well.

## What to know before switching

Connecting an addon doesn't import your Stremio account, addon list, saved titles, or watch history. Velvet uses supported stream and subtitle resources from the addons you add; it doesn't reproduce every Stremio addon feature.

Keep addon links private. They can contain account credentials. Enter them directly in Velvet's setup page.

[Install Velvet](https://getvelvet.tv/#install) · [Addon compatibility and setup](../PLUGINS.md#custom-stremio-addons) · [Other setups](../FOR-YOUR-SETUP.md)
