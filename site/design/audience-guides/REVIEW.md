# Audience guide review

The site now has a setup index at `/for` and individual guides for Stremio, debrid accounts, Jellyfin, Plex, Kodi, and local libraries or WebDAV. The homepage links directly to all six; the shared footer links to the index. Each guide explains what carries over, what Velvet adds, setup requirements, and compatibility limits, then links to installation and its longer repository guide.

The authoritative direction and evidence review live in [the local design record](../../.crumb/design/audience-guides/record.json). Existing Velvet v3 styling takes precedence over the optional Taste landing-page defaults. These are reading pages: a single source-picker capture explains version selection on the index, and no new motion or sound is introduced.

## Rendered review

ROUND 1

Seen in one second: a setup index or a clearly named audience guide, with a visible installation action.

Idea: use the sources people already know as their path into Velvet, then keep benefits beside the requirements of that setup.

Live thing: native links from the setup index to individual guides, with breadcrumbs and section links. No new scripted interactions.

Layout words by section: index hero = split / setups = list / shared requirements = editorial columns. Guide masthead = title and introduction / chapters = editorial columns / next step = installation and detailed setup links.

Scores against the optional landing-page rubric: design 6.5 · usability 8 · creativity 6 · content 8 → overall 7.0. The sparse imagery, existing button treatment, and repeated reading layout intentionally suit a documentation extension rather than an award-site brief. These are model-supplied judgments, not independent certification.

Most visible findings:

1. At 320px the header wrapped both navigation labels. Hide the redundant header index link at that width; the breadcrumb and footer retain the route back. Rebuilt and recaptured after the fix.
2. An early screenshot run retained keyboard focus on the skip link, covering the brand in captures. Keep the keyboard check, then blur before recording the normal reading state.
3. No other blocking layout issue was observed in the representative full-page captures. Desktop chapter labels share one axis, body text stays readable, and phone chapters stack in reading order.

ROUND 2

The final production-bundle captures show an unwrapped 320px install action, visible brand, and readable content through the footer. No further repair is required within this scope. Scores and rubric limitations remain as above.

## Evidence and checks

- [Desktop setup index](index-desktop.png), [tablet setup index](index-tablet.png), [phone Stremio guide](stremio-phone.png), and [320px local-library guide](local-small-phone.png) were opened and reviewed as actual rendered images.
- [Browser measurements](browser-metrics.json) cover all seven new pages plus the homepage at 1440×900, 768×1024, 390×844, and 320×800: 32 combinations. No horizontal overflow or brand/navigation overlap was measured. Fonts loaded, fragment targets exist, and first keyboard focus reaches the skip link. New-page titles occupy at most two lines.
- [Check receipts](checks.json): TypeScript passed; the site suite passed 148 tests with two PowerShell-dependent tests skipped; Worker dry-run build passed without uploading; guide source lint passed. Repository hygiene and whitespace checks also passed before the local commit.
- Reproduce the build with `cd site` and `npm ci`, `npm run typecheck`, `npm test`, and `npx wrangler deploy --dry-run --outdir .wrangler/audience-build`. For visual review, serve the resulting Worker with the checked-in `public` assets and inspect the routes at the widths above. Browser capture ran in an isolated omabox desktop.

The stock Taste inspector could not run inside that desktop because its installed tool-directory mount was refused. Project-local Chromium measurements and screenshots supplied the rendered review instead. Physical phone behavior and screen-reader output remain untested. The evidence covers guide layout and navigation, not end-to-end playback or provider availability. No publication or deployment was performed.
