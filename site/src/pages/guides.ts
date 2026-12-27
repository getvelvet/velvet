import { html, type Markup } from "./html.ts";
import { layout } from "./layout.ts";

export interface Guide {
  slug: string;
  /** Short name used in lists and breadcrumbs. */
  audience: string;
  /** Mid-sentence name for inline link rows. Defaults to the audience. */
  inline?: string;
  title: string;
  /** One line for the setup list. */
  summary: string;
  lede: string;
  /** Longer reference in docs/for-users. */
  document: string;
  keep: string;
  get: string;
  setup: string;
  know: string;
}

const SECTIONS = [
  { id: "keep", title: "What you keep" },
  { id: "get", title: "What you get" },
  { id: "setup", title: "Setting it up" },
  { id: "know", title: "Good to know" },
] as const;

// Short public editions of docs/for-users. Keep compatibility and setup claims aligned with
// those guides; they hold the longer reference.
const GUIDES: Guide[] = [
  {
    slug: "stremio",
    audience: "Stremio",
    title: "If you use Stremio",
    summary: "Add your stream and subtitle addons once instead of on every TV.",
    lede: "Paste your compatible addon links on one home computer. Velvet checks each release against your TV and soundbar so you stop guessing from a wall of filenames.",
    document: "STREMIO.md",
    keep: "Compatible stream and subtitle addons, including AIOStreams, Comet, MediaFusion, and Torrentio. Support depends on what the addon returns. For Usenet, choose the AIOStreams service so your instance serves the video stream; Velvet can’t play a bare NZB.",
    get: "Configure addons once on the home computer and every TV shares them. Because Stremio addons usually return many releases per title, Velvet avoids transcoding by ranking those copies against each TV’s hardware decoder and audio path (such as an optical soundbar or HDMI eARC) and starting a native print right away. Your phone works as the remote and keyboard, or plays in a browser through Watch Here (remuxing the container with -c:v copy, never re-encoding video, and downmixing surround audio to stereo AAC or Late-night audio when needed).",
    setup: "Install Velvet on a computer that stays on, then paste your addon link under Stream Sources on Velvet’s private setup page. Connect a TV or open the phone remote. If an addon returns torrent hashes rather than ready-to-play links, connect a playback provider in Velvet too.",
    know: "Velvet doesn’t import your Stremio account, addon list, saved titles, or watch history, and it only reads stream and subtitle resources from an addon. Addon links often embed account keys, so enter them only on your own Velvet setup page.",
  },
  {
    slug: "debrid",
    audience: "Debrid",
    title: "If you have a debrid account",
    summary: "Connect Real-Debrid, Premiumize, or TorBox and let Velvet pick a playable release.",
    lede: "Keep your existing playback subscription. Velvet searches cached releases and starts a print your TV can decode natively.",
    document: "DEBRID.md",
    keep: "Real-Debrid, Premiumize, and TorBox connect through the optional companion provider pack. AllDebrid works through a compatible Stremio addon configured with your account.",
    get: "Instead of squinting at release tags to guess which file has working audio, Velvet inspects available releases against each TV’s hardware decoder and soundbar and starts a native match in under a second. Picking a compatible print upfront is how Velvet skips server-side video transcoding. Debrid streams sit beside your local folders or media servers, and your phone handles search, remote control, and bedside browser playback with Watch Here.",
    setup: "Install Velvet on an always-on computer, add the companion provider pack, then link your account on the setup page. Pair it with a catalog to browse and a source that finds streams (a playback account alone doesn’t search). Already using a compatible addon tied to your debrid key? Add it under Stream Sources and skip the plugin.",
    know: "Velvet is free software; your debrid subscription stays separate, and Velvet doesn’t guarantee a given title is cached. TorBox plugin playback currently requires cached files. Your provider’s rules on concurrent locations and IP limits still apply, including away from home.",
  },
  {
    slug: "jellyfin",
    audience: "Jellyfin",
    title: "If you run Jellyfin",
    summary: "Keep your Jellyfin server and browse its library next to your other sources.",
    lede: "Jellyfin stays in charge of your files and metadata. Velvet connects to it as a direct-play client you can pair with local folders or stream addons.",
    document: "JELLYFIN.md",
    keep: "Your Jellyfin server stays untouched and your files stay where they are. You don’t need to copy media into Velvet or add a streaming subscription.",
    get: "One native TV interface across Android TV and Fire TV (plus the LG webOS preview), paired with a zero-install phone remote. When you keep multiple versions of a title or pair Jellyfin with other sources, Velvet ranks them against each TV’s decoder and sound path and plays a native copy directly. In a phone or laptop browser, Watch Here remuxes the container (-c:v copy, never re-encoding video) and can downmix surround tracks to stereo AAC or Late-night audio (Night mix). Syncing watch state with Jellyfin is opt-in: each direction is a separate switch that stays off until you turn it on.",
    setup: "Run Velvet on an always-on computer that can reach your server. Public Jellyfin URLs go under Media Servers on the setup page. A server on your home network has to be added on the Velvet computer itself (via velvet-brain adapter add) with private-network access turned on there. Sync the library, then connect a screen.",
    know: "Velvet plays the original video and never converts it on the fly. If you only have a single Jellyfin file in a video codec an older TV genuinely cannot decode, Velvet won’t transcode it for that screen; test those titles first and keep Jellyfin’s own client handy if you rely on server transcoding. Jellyfin also needs to stay running during playback, and its other settings stay in Jellyfin.",
  },
  {
    slug: "plex",
    audience: "Plex",
    title: "If you run Plex",
    summary: "Connect your Plex library without the cluttered home screen or server transcodes.",
    lede: "Plex keeps managing your media folders. Velvet plugs into your server for a clean library wall alongside any local folders or stream addons you add.",
    document: "PLEX.md",
    keep: "Your Plex server and library stay exactly as they are. Nothing gets moved or duplicated, and you don’t need a streaming subscription to watch your own files.",
    get: "Your library gets the whole wall with no ad-supported channels or third-party promos in the way. If a title has multiple versions in Plex or also exists in another connected source, Velvet picks a copy your TV’s hardware decoder and audio path can play natively instead of forcing a server transcode. On a phone or laptop browser, Watch Here copies the video stream untouched into a browser-ready container and downmixes surround sound for headphones or Late-night audio. You can pull watched status from Plex or write plays back; each direction is a separate switch that stays off by default.",
    setup: "Install Velvet on an always-on computer that can reach Plex. Add a public server and its token under Media Servers on the setup page. A Plex server on your home network must be added on the Velvet computer itself with private-network access enabled there, then synced before you connect a TV.",
    know: "Velvet doesn’t ask Plex to transcode, and it won’t transcode video itself. If a movie only exists as one file in a video codec an older TV genuinely can’t decode, that screen won’t play it through Velvet. Plex must stay running while you watch, its extra services stay in Plex, and reaching your library away from home requires a private route back to your Velvet computer such as Tailscale.",
  },
  {
    slug: "kodi",
    audience: "Kodi",
    title: "If you use Kodi",
    summary: "Move catalogs and scraping off your TV sticks so you stop maintaining builds.",
    lede: "Kodi runs everything on the TV box itself. Velvet moves catalog indexing and source lookup onto one home computer so every TV stays thin.",
    document: "KODI.md",
    keep: "Your underlying media. Connect local folders, Jellyfin, Plex, or WebDAV, and use Velvet’s provider plugins or compatible Stremio addons for streaming. If you use Kodi Red Light, Velvet includes a dedicated importer for its watched database; other watch histories can be converted to Velvet’s JSON format.",
    get: "Low-RAM streaming sticks stop choking on heavy skins and Python scrapers because that work moves to your home computer. You configure sources once instead of nursing separate builds on each TV. Velvet also ranks streams against each TV’s video decoder and audio setup rather than handing you a raw link list, keeps resume state synced across rooms, and turns your phone into the remote and browser player.",
    setup: "Install Velvet on an always-on home computer, connect your libraries or streaming sources, then sideload the TV app. Keep Velvet alongside Kodi for a few days while you check your usual video and audio formats.",
    know: "Kodi addons, skins, and configuration files don’t transfer to Velvet. The Red Light importer runs a one-time history copy rather than ongoing sync. Velvet focuses on movies, series, and anime with direct-play video only (no on-the-fly video transcoding), so check any live TV or music features before retiring Kodi.",
  },
  {
    slug: "local-libraries",
    audience: "Your own files & WebDAV",
    inline: "your own files",
    title: "If you have your own files",
    summary: "Turn local folders or WebDAV into a proper TV library.",
    lede: "Leave your MKVs and MP4s where they already live. Point Velvet at local folders or a WebDAV server to browse posters across your TVs and phone, with no streaming account.",
    document: "LOCAL-LIBRARIES.md",
    keep: "Your drives and folder layout. Local folders work on Linux, macOS, and Windows; network shares work once mounted on the Velvet computer, and WebDAV connects directly as a server.",
    get: "Velvet scans your folders into a matched poster wall with season views and cross-room resume points, without asking you to run a transcoding media server. When you store multiple cuts of a title, Velvet picks a print the TV can decode natively. Control any living-room TV from your phone, or use Watch Here in a browser where the Brain remuxes the container (-c:v copy, video untouched) and adapts surround audio to stereo AAC or Late-night audio.",
    setup: "Install Velvet on an always-on computer, then add your folder on the setup page and grant read access. Removable drives have a dedicated setting so unplugged disks are handled cleanly. Public WebDAV servers go under Media Servers; a WebDAV server on your home network has to be added on the Velvet computer itself with private-network access turned on.",
    know: "Your drive or server has to stay online during playback. Velvet doesn’t manage downloads or rename files, though Usenet video served through AIOStreams works as a stream source. Velvet never transcodes video on the fly: if you only have a single file in a video codec an older TV or browser can’t decode, it won’t play on that screen (Watch Here can adapt audio for a browser, not unsupported video). WebDAV progress stays in Velvet and isn’t sent back to WebDAV.",
  },
];

/** Public guide paths, for the sitemap. */
export const GUIDE_PATHS = ["/for", ...GUIDES.map((guide) => `/for/${guide.slug}`)];

export function guideForSlug(slug: string): Guide | undefined {
  return GUIDES.find((guide) => guide.slug === slug);
}

/** One inline row of guide links, for places too small for the full list. */
export function guideLinks(): Markup {
  return html`${GUIDES.map((guide, index) => html`${index === 0 ? "" : " · "}<a href="/for/${guide.slug}">${guide.inline ?? guide.audience}</a>`)}`;
}

export function guideList(): Markup {
  return html`<ul class="setup-list">${GUIDES.map((guide) => html`<li>
    <a href="/for/${guide.slug}"><span class="setup-name">${guide.audience}</span><span class="setup-summary">${guide.summary}</span></a>
  </li>`)}</ul>`;
}

interface GuideModel {
  origin: string;
  repoUrl: string;
}

const INDEX_TITLE = "Already have a setup?";
const INDEX_LEDE = "Velvet connects to the libraries and stream addons you already use. Pick yours to see what carries over and where the limits are.";
const INDEX_NOTE = "Use more than one? Local folders, media servers, and stream addons all work together in the same Velvet.";

function navigation(): Markup {
  return html`<ul class="nav-links">
    <li class="guide-nav-index"><a href="/for">Your setup</a></li>
    <li class="nav-wide"><a href="/away">Away</a></li>
    <li><a class="button button-primary nav-cta" href="/#install">Install Velvet</a></li>
  </ul>`;
}

export function renderGuideIndex(model: GuideModel): string {
  const main = html`<section class="section section-tight section-last" aria-labelledby="setup-title">
    <div class="wrap guide-masthead">
      <h1 id="setup-title" class="guide-title">${INDEX_TITLE}</h1>
      <p class="section-lede">${INDEX_LEDE}</p>
      ${guideList()}
      <p class="guide-note">${INDEX_NOTE}</p>
      <p class="hero-actions"><a class="button button-primary" href="/#install">Install Velvet</a></p>
    </div>
  </section>`;
  return layout({ ...model, path: "/for", title: "Velvet with the setup you already have · Velvet", description: "Coming from Stremio, Jellyfin, Plex, Kodi, a debrid account, or your own files? See what carries over to Velvet and what doesn’t.", bodyClass: "page-guides", nav: navigation(), main });
}

export function renderGuide(model: GuideModel, guide: Guide): string {
  const main = html`<section class="section section-tight" aria-labelledby="guide-title">
    <div class="wrap guide-masthead">
      <nav class="guide-breadcrumb" aria-label="Breadcrumb"><ol>
        <li><a href="/">Home</a></li><li><a href="/for">Your setup</a></li><li aria-current="page">${guide.audience}</li>
      </ol></nav>
      <h1 id="guide-title" class="guide-title">${guide.title}</h1>
      <p class="section-lede">${guide.lede}</p>
    </div>
  </section>
  <div class="wrap guide-body">
    ${SECTIONS.map((section) => html`<section class="guide-section" id="${section.id}" aria-labelledby="${section.id}-title">
      <h2 id="${section.id}-title">${section.title}</h2>
      <p class="guide-copy">${guide[section.id]}</p>
    </section>`)}
    <div class="guide-next">
      <p class="hero-actions"><a class="button button-primary" href="/#install">Install Velvet</a><a class="button" href="${model.repoUrl}/blob/master/docs/for-users/${guide.document}">Full setup details</a></p>
      <p><a href="/for">Other setups</a></p>
    </div>
  </div>`;
  return layout({ ...model, path: `/for/${guide.slug}`, title: `${guide.title} · Velvet`, description: guide.lede, bodyClass: "page-guides", nav: navigation(), main });
}

/** The Markdown twin of /for. */
export function renderGuideIndexMarkdown(model: GuideModel): string {
  return `# ${INDEX_TITLE}

${INDEX_LEDE}

${GUIDES.map((guide) => `- [${guide.audience}](${model.origin}/for/${guide.slug}): ${guide.summary}`).join("\n")}

${INDEX_NOTE}

Install: ${model.origin}/llms.txt
`;
}

/** The Markdown twin of /for/<slug>. */
export function renderGuideMarkdown(model: GuideModel, guide: Guide): string {
  return `# ${guide.title}

${guide.lede}

${SECTIONS.map((section) => `## ${section.title}\n\n${guide[section.id]}`).join("\n\n")}

- [Full setup details](${model.repoUrl}/blob/master/docs/for-users/${guide.document})
- [Other setups](${model.origin}/for)
- Install: ${model.origin}/llms.txt
`;
}
