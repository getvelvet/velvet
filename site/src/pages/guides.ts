import { html, type Markup } from "./html.ts";
import { layout } from "./layout.ts";

interface GuideSection {
  id: string;
  title: string;
  paragraphs: string[];
}

export interface Guide {
  slug: string;
  audience: string;
  title: string;
  summary: string;
  intro: string;
  document: string;
  sections: GuideSection[];
}

// Short public-facing editions of docs/for-users. Keep compatibility and setup claims aligned
// with those guides; the linked repository documents hold the longer setup references.
const GUIDES: Guide[] = [
  {
    slug: "stremio",
    audience: "Stremio users",
    title: "Velvet for Stremio",
    summary: "Bring compatible addons. Set up your sources once for the house.",
    intro: "Your familiar stream sources, with a different way to watch. Connect compatible Stremio addons to Velvet and let your home computer handle finding and choosing versions for each TV.",
    document: "STREMIO.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "Velvet accepts compatible stream and subtitle addon links, including AIOStreams, Comet, MediaFusion, and Torrentio configurations. Add the sources you already use on Velvet’s private setup page.",
        "Compatibility depends on what each addon returns. Connecting an addon doesn’t import your Stremio account, saved titles, addon list, or watch history.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Your home computer finds sources and ranks versions for your TV’s picture and sound capabilities. Configure it once, then connect supported screens around the house.",
        "Your phone becomes a remote, a search keyboard, and a player through Watch Here. Velvet keeps its own viewing progress across connected screens.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Install the Velvet Brain on a computer that stays on. Add your compatible addon under Stream Sources on the private setup page, then connect a TV or open the Phone Remote.",
        "An addon that supplies playback links uses the account configured with that addon. An addon that returns torrent results also needs a compatible playback provider configured in Velvet.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "Velvet uses supported stream and subtitle resources; it doesn’t reproduce every Stremio addon feature. Try your usual sources before changing your everyday setup.",
        "Addon links can contain account credentials. Enter them directly into Velvet’s setup page and keep them private.",
      ] },
    ],
  },
  {
    slug: "debrid",
    audience: "Debrid users",
    title: "Your account, with Velvet",
    summary: "Connect your playback account. Browse and watch across supported screens.",
    intro: "Keep your existing playback account and connect it to Velvet. Browse on your TV, use your phone as the remote, and keep your own files and server libraries alongside streaming sources.",
    document: "DEBRID.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "The optional companion provider pack supplies playback plugins for Real-Debrid, Premiumize, and TorBox. Compatible addons that supply playback links can use the account configured with the addon, including AllDebrid.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Velvet gathers available sources and ranks versions for your TV and sound setup, so you have less release information to sort through. Connect your sources on the Brain once and use them from your supported screens.",
        "Your phone works as a remote and browser player. Your local files and connected server libraries can sit beside your streaming sources.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Install Velvet on a home computer that stays on. For provider plugins, install the companion provider pack and connect your account on Velvet’s private setup page. You also need a catalog for browsing and a source that finds streams.",
        "Already using a compatible addon configured with your account? Add it under Stream Sources. An addon supplying playback links can use that account without a separate Velvet playback plugin.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "Velvet is free software. Provider accounts remain separate, and availability depends on your sources and account. TorBox plugin playback currently requires cached files.",
        "Your provider’s connection restrictions still apply, including away from home. Velvet’s routing doesn’t grant permission to use an account from multiple locations.",
      ] },
    ],
  },
  {
    slug: "jellyfin",
    audience: "Jellyfin users",
    title: "Velvet for Jellyfin",
    summary: "Keep your server and files. Play your library through Velvet.",
    intro: "Your Jellyfin server stays in place. Connect its library to Velvet for another way to browse and watch, alongside any other sources you choose to add.",
    document: "JELLYFIN.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "Jellyfin continues to hold and manage your library. Your files stay where they are, and you don’t need a paid streaming account to play them through Velvet.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Velvet brings library sources into its source picker and ranks them for your screen’s picture and sound capabilities. Control a supported TV from your phone or use Watch Here in a browser.",
        "Importing watch state from Jellyfin and sending playback updates back are separate options you can enable. Connecting the library doesn’t automatically turn both on.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Run the Velvet Brain on an always-on computer that can reach Jellyfin. Publicly reachable servers can be added under Media Servers on the private setup page.",
        "For a server on your home network, add the connection on the Brain computer and explicitly enable private-network access there. Sync the library, then connect a supported screen. Jellyfin still needs to be available during playback.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "The connection provides library playback and optional watch-state sharing. It doesn’t bring every Jellyfin feature or account setting into Velvet.",
        "Velvet plays the original video without converting it for an incompatible screen. If you rely on Jellyfin converting files for a device, try representative files in Velvet before changing your everyday setup.",
      ] },
    ],
  },
  {
    slug: "plex",
    audience: "Plex users",
    title: "Velvet for Plex",
    summary: "Connect your existing library alongside your other sources.",
    intro: "Keep the Plex server that manages your files. Connect it to Velvet and choose what to watch from your server library, local folders, and other connected sources.",
    document: "PLEX.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "Your library stays on your Plex server. There’s no need to move your files or add a streaming provider to watch that library through Velvet.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Velvet ranks available versions for your TV and sound setup. Use the Phone Remote to search and control playback, or watch in your phone or laptop browser.",
        "You can separately opt into importing watch state from Plex and sending Velvet playback updates back to Plex. Choose the directions you want.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Install the Velvet Brain on an always-on computer that can reach Plex. Publicly reachable servers can be connected with their server token under Media Servers on the private setup page.",
        "For a server on your home network, add the connection on the Brain computer and explicitly enable private-network access there. Sync the library and connect a screen. Plex remains part of the playback path and needs to stay available.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "The connection covers your server library and optional watch-state sharing. It doesn’t reproduce every Plex feature, service, or account setting.",
        "Velvet doesn’t ask Plex to convert video for unsupported screens. Check the files you usually watch on each device. Away-from-home playback also needs a working connection to your home Brain, such as Tailscale.",
      ] },
    ],
  },
  {
    slug: "kodi",
    audience: "Kodi users",
    title: "Velvet for Kodi users",
    summary: "Move source selection off the TV. Reconnect the libraries you use.",
    intro: "If maintaining an addon setup on every TV has become a chore, Velvet moves catalog browsing, artwork preparation, and source selection onto one home computer. The TV runs the viewing interface and plays the selected file.",
    document: "KODI.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "Connect local folders, Jellyfin, Plex, or WebDAV libraries. For streaming, choose supported Velvet provider plugins or compatible Stremio addons and connect your playback account.",
        "Kodi Red Light users have a dedicated watch-history importer. Other exports need conversion to Velvet’s supported JSON format.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Configure sources on the Brain once and use them from each connected screen. Velvet ranks versions against your TV’s picture and sound capabilities and keeps viewing progress across its screens.",
        "Your phone becomes the remote and search keyboard, with Watch Here for playback in a browser.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Install the Brain on a computer that stays on. Connect your libraries or playback providers, then install Velvet on a supported TV. Test the titles and audio formats you use most alongside your current setup.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "Kodi addons, skins, and configuration files don’t transfer into Velvet. Reconnect sources through Velvet’s supported integrations. The Red Light importer transfers history; it doesn’t keep Kodi and Velvet synchronized.",
        "Velvet focuses on movies, series, and anime. Check any other features your Kodi setup depends on individually before switching.",
      ] },
    ],
  },
  {
    slug: "local-libraries",
    audience: "Local library & WebDAV users",
    title: "Your files, with Velvet",
    summary: "Watch the files you already have. No streaming account required.",
    intro: "Keep your movie and series files where they are. Connect folders your home computer can read, or a WebDAV library, then browse and watch from supported TVs and your phone.",
    document: "LOCAL-LIBRARIES.md",
    sections: [
      { id: "keep", title: "What you can keep", paragraphs: [
        "Keep your storage and video files. Local folders work on Linux, macOS, and Windows. Network shares need to be mounted where the Brain can read them; WebDAV uses a server connection.",
        "A streaming account isn’t required to play your own files.",
      ] },
      { id: "adds", title: "What Velvet adds", paragraphs: [
        "Velvet indexes files for browsing and makes them available across connected screens. Your library can sit beside other sources, with viewing progress for playback through Velvet.",
        "Control the TV from your phone or play through Watch Here in a browser.",
      ] },
      { id: "setup", title: "What needs setup", paragraphs: [
        "Install the Brain on a computer that stays on. Add a local library on the setup page and give the Brain permission to read it. For removable drives, use the removable-library settings. Scan the library and connect a screen.",
        "Publicly reachable WebDAV servers can be added under Media Servers. A server on your home network needs host-side setup on the Brain computer, with private-network access explicitly enabled.",
      ] },
      { id: "limits", title: "Before you switch", paragraphs: [
        "Your storage needs to stay connected and reachable. Velvet doesn’t download or organize new files through Radarr, Sonarr, or Usenet integrations.",
        "Each screen needs to support the original video format. Watch Here can adapt audio for browsers, but it doesn’t convert unsupported video. WebDAV viewing progress stays in Velvet; watched status isn’t sent back to WebDAV.",
      ] },
    ],
  },
];

export function guideForSlug(slug: string): Guide | undefined {
  return GUIDES.find((guide) => guide.slug === slug);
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

function navigation(): Markup {
  return html`<ul class="nav-links">
    <li class="guide-nav-index"><a href="/for">Your setup</a></li>
    <li class="nav-wide"><a href="/away">Away</a></li>
    <li><a class="button button-primary nav-cta" href="/#install">Install Velvet</a></li>
  </ul>`;
}

export function renderGuideIndex(model: GuideModel): string {
  const main = html`<section class="section section-tight" aria-labelledby="setup-title">
    <div class="wrap setup-intro">
      <div>
        <h1 id="setup-title" class="guide-title">Your setup, with Velvet.</h1>
        <p class="section-lede">Start with what you already use. See what you can keep, what Velvet adds, and what you’ll need to connect.</p>
        <p class="guide-intro-note">Use more than one? Your libraries and streaming sources can sit together in the same Velvet setup.</p>
        <p class="hero-actions"><a class="button button-primary" href="#setups">Find your setup</a></p>
      </div>
      <figure class="setup-capture">
        <img src="/assets/screens/source-picker.webp?v=9" width="1920" height="1080" alt="Velvet’s source picker showing different video versions and audio compatibility labels.">
        <figcaption>Available versions, ranked for your screen and sound setup.</figcaption>
      </figure>
    </div>
  </section>
  <section class="section" id="setups" aria-labelledby="setups-title">
    <div class="wrap">
      <h2 id="setups-title">What do you use today?</h2>
      ${guideList()}
    </div>
  </section>
  <section class="section section-last" aria-labelledby="brain-title">
    <div class="wrap guide-section">
      <h2 id="brain-title">One home Brain</h2>
      <div class="guide-copy">
        <p>Velvet runs on a computer that stays on at home. Connect supported Android TV, Google TV, or Fire TV devices, an LG webOS preview, or your phone or laptop browser.</p>
        <p>The Brain handles browsing and source selection. Video stays in its original format, so your screen still needs to support it. Your connected libraries and accounts supply what you watch.</p>
        <p><a class="button button-primary" href="/#install">Install Velvet</a></p>
      </div>
    </div>
  </section>`;
  return layout({ ...model, path: "/for", title: "What Velvet means for your setup · Velvet", description: "Coming from Stremio, Jellyfin, Plex, Kodi, a debrid account, or your own library? See what you keep, what Velvet adds, and how to connect.", bodyClass: "page-guides", nav: navigation(), main });
}

export function renderGuide(model: GuideModel, guide: Guide): string {
  const main = html`<section class="section section-tight" aria-labelledby="guide-title">
    <div class="wrap guide-masthead">
      <nav class="guide-breadcrumb" aria-label="Breadcrumb"><ol>
        <li><a href="/">Home</a></li><li><a href="/for">Your setup</a></li><li aria-current="page">${guide.audience}</li>
      </ol></nav>
      <h1 id="guide-title" class="guide-title">${guide.title}</h1>
      <p class="section-lede">${guide.intro}</p>
      <p class="hero-actions"><a class="button button-primary" href="/#install">Install Velvet</a></p>
      <nav class="guide-contents" aria-label="On this page"><ul>${guide.sections.map((section) => html`<li><a href="#${section.id}">${section.title}</a></li>`)}</ul></nav>
    </div>
  </section>
  <div class="wrap guide-body">
    ${guide.sections.map((section) => html`<section class="guide-section" id="${section.id}" aria-labelledby="${section.id}-title">
      <h2 id="${section.id}-title">${section.title}</h2>
      <div class="guide-copy">${section.paragraphs.map((paragraph) => html`<p>${paragraph}</p>`)}</div>
    </section>`)}
    <section class="guide-section guide-next" aria-labelledby="next-title">
      <h2 id="next-title">Try your setup</h2>
      <div class="guide-copy">
        <p>Keep your current setup available while you try Velvet on the screens and files you use most.</p>
        <p class="hero-actions"><a class="button button-primary" href="/#install">Install Velvet</a><a class="button" href="${model.repoUrl}/blob/master/docs/for-users/${guide.document}">More setup details</a></p>
        <p><a href="/for">Explore other setups</a> · <a href="/away">Watching away from home</a></p>
      </div>
    </section>
  </div>`;
  return layout({ ...model, path: `/for/${guide.slug}`, title: `What Velvet means for ${guide.audience} · Velvet`, description: guide.intro, bodyClass: "page-guides", nav: navigation(), main });
}
