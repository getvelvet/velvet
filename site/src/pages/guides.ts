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
    summary: "Add your stream and subtitle addons once and every screen can use them.",
    lede: "Add the addon links you already use. Your home computer finds the streams and picks the version each TV can play.",
    document: "STREMIO.md",
    keep: "Compatible stream and subtitle addons, including AIOStreams, Comet, MediaFusion, and Torrentio. For Usenet, choose the AIOStreams service so your instance serves the video. Velvet can’t play a bare NZB.",
    get: "It’s fast. Your home computer does the heavy work and the TV app is native, so menus run at 60 fps and streams start right away, even on a cheap stick. You also set sources up once instead of on every device. Velvet is smart about which copy to play: it picks the one that fits each TV’s picture and sound, and keeps your place across screens. Your phone is the remote and the keyboard, and Watch Here plays in its browser.",
    setup: "Install Velvet on a computer that stays on. Paste your addon link under Stream Sources on the setup page, then connect a TV or open the phone remote. If the addon returns torrents instead of ready-to-play links, you also need a playback provider connected in Velvet.",
    know: "Velvet doesn’t import your Stremio account, addon list, saved titles, or watch history, and it only uses the stream and subtitle parts of an addon. Addon links can contain your account keys, so paste them into the setup page and nowhere else.",
  },
  {
    slug: "debrid",
    audience: "Debrid",
    title: "If you have a debrid account",
    summary: "Connect Real-Debrid, Premiumize, or TorBox and watch on every screen.",
    lede: "Keep your account. Velvet connects to it, finds the streams, and picks the version each TV can play.",
    document: "DEBRID.md",
    keep: "Real-Debrid, Premiumize, and TorBox work through the optional provider pack. AllDebrid works through a compatible Stremio addon that’s set up with your account.",
    get: "It’s fast and it’s smart. Velvet ranks every copy for your TV and sound setup in under a second and starts the best one, so you can stop reading release names. The TV app is native and runs at 60 fps, even on a cheap stick. Your own files and Jellyfin or Plex libraries show up next to your streaming sources, and your phone is the remote.",
    setup: "Install Velvet on a computer that stays on, add the provider pack, and connect your account on the setup page. You also need a catalog to browse and a source that finds streams. Already have an addon configured with your account? Add it under Stream Sources and skip the plugin.",
    know: "Velvet is free, but your debrid account is still its own subscription. TorBox only plays cached files for now. Your provider’s rules about locations and connections still apply, including away from home.",
  },
  {
    slug: "jellyfin",
    audience: "Jellyfin",
    title: "If you run Jellyfin",
    summary: "Keep your server and play its library through Velvet.",
    lede: "Jellyfin keeps managing your library. Velvet connects to it and gives you another way to browse and play it, next to anything else you add.",
    document: "JELLYFIN.md",
    keep: "Your server and your files, right where they are. You don’t need a streaming account to play them.",
    get: "A fast way through your library. Your home computer does the heavy work and the TV app is native, so menus run at 60 fps, even on a cheap stick. Your library shows up in Velvet’s source picker, ranked for each screen’s picture and sound. Control the TV from your phone or watch in a browser with Watch Here. Watch state can go both ways, and each direction is a separate switch that stays off until you turn it on.",
    setup: "Run Velvet on an always-on computer that can reach Jellyfin. A server with a public address goes under Media Servers on the setup page. A server on your home network has to be added on the Velvet computer itself, with private-network access turned on there. Then sync the library and connect a screen.",
    know: "Velvet plays the original file and never converts it. If you count on Jellyfin transcoding for a device, test a few of those files first. Jellyfin has to be running during playback, and its other features and account settings stay in Jellyfin.",
  },
  {
    slug: "plex",
    audience: "Plex",
    title: "If you run Plex",
    summary: "Connect your Plex library next to your other sources.",
    lede: "Plex keeps managing your files. Velvet connects to your server and plays that library next to your local folders and other sources.",
    document: "PLEX.md",
    keep: "Your server and your library, right where they are. You don’t need to move files or add a streaming provider.",
    get: "A fast way through your library. Your home computer does the heavy work and the TV app is native, so menus run at 60 fps, even on a cheap stick. Velvet ranks the available versions for your TV and sound setup. Search and control playback from your phone, or watch in a phone or laptop browser. Watch state can go both ways, and each direction is a separate switch that stays off until you turn it on.",
    setup: "Run Velvet on an always-on computer that can reach Plex. A server with a public address goes under Media Servers on the setup page, with its server token. A server on your home network has to be added on the Velvet computer itself, with private-network access turned on there. Then sync the library and connect a screen.",
    know: "Velvet doesn’t ask Plex to transcode, so check the files you usually watch on each device. Plex has to stay running, and its other features and services stay in Plex. Away from home you need a way back to your Velvet computer, like Tailscale.",
  },
  {
    slug: "kodi",
    audience: "Kodi",
    title: "If you use Kodi",
    summary: "Stop maintaining addons on every TV.",
    lede: "Velvet moves browsing, artwork, and source picking onto one home computer. The TV shows the interface and plays the file.",
    document: "KODI.md",
    keep: "Your libraries. Local folders, Jellyfin, Plex, and WebDAV all connect. For streaming, use Velvet’s provider plugins or compatible Stremio addons with your playback account. Kodi Red Light watch history has its own importer; other exports need converting to Velvet’s JSON format.",
    get: "It’s fast, because the TV stops doing the work. Your home computer handles sources and artwork, and the native TV app runs at 60 fps, even on a cheap stick. You set sources up once and they work on every screen. Velvet is smart about versions, picking the right one for each TV’s picture and sound. It keeps your place across screens and makes your phone the remote and keyboard.",
    setup: "Install Velvet on a computer that stays on, connect your libraries or providers, then install the TV app. Run it next to Kodi for a while and test the titles and audio formats you care about.",
    know: "Kodi addons, skins, and configuration files don’t transfer. The Red Light importer copies your history once and doesn’t keep the two in sync. Velvet is for movies, series, and anime, so check anything else your Kodi setup does before you switch.",
  },
  {
    slug: "local-libraries",
    audience: "Your own files & WebDAV",
    inline: "your own files",
    title: "If you have your own files",
    summary: "Watch the files you already have. No streaming account needed.",
    lede: "Leave your movies and shows where they are. Point Velvet at your folders or a WebDAV server and watch from your TVs and your phone.",
    document: "LOCAL-LIBRARIES.md",
    keep: "Your storage and your files. Local folders work on Linux, macOS, and Windows. Network shares need to be mounted on the Velvet computer, and WebDAV connects as a server.",
    get: "Fast browsing on every screen. Your home computer does the indexing and the TV app is native, so menus run at 60 fps, even on a cheap stick. You can browse your files next to any other sources you add, and Velvet remembers where you stopped. Your phone is the remote, or the player with Watch Here.",
    setup: "Install Velvet on a computer that stays on, add the folder on the setup page, and give Velvet permission to read it. Removable drives have their own setting. A WebDAV server with a public address goes under Media Servers. One on your home network has to be added on the Velvet computer itself, with private-network access turned on there.",
    know: "Your storage has to stay connected. Velvet doesn’t manage downloads or organize files. You can play Usenet video served by AIOStreams. Each screen has to support the original video format: Watch Here can adapt audio for a browser, but not video. WebDAV progress stays in Velvet and isn’t sent back to WebDAV.",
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
const INDEX_LEDE = "Velvet connects to what you already use and makes it fast on every screen. Pick yours to see what carries over and what doesn’t.";
const INDEX_NOTE = "Use more than one? They all work together in the same Velvet.";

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
