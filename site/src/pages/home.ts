import { escapeHtml, html, trusted, type Markup } from "./html.ts";
import { layout } from "./layout.ts";
import { guideLinks } from "./guides.ts";

export interface HomeModel {
  origin: string;
  repoUrl: string;
  repoSlug: string;
  sponsorsUrl: string;
  /** Validated Downloader code (digits only), or null while it has not been minted. */
  downloaderCode: string | null;
}

/** The TV captures the hero cycles through. The first is served in the page; the rest load on demand. */
const REEL: { name: string; label: string; caption: string; width: number; height: number; alt: string }[] = [
  {
    name: "browse",
    label: "Browse",
    caption: "The Movies wall, with one details line for the film in focus.",
    width: 1920,
    height: 1080,
    alt: "Velvet on a TV: the Movies wall with Trending selected, a six-poster row, and one details line for the focused film reading 2026, PG-13, 2h 32m, ends at 11:14 PM.",
  },
  {
    name: "source-picker",
    label: "Choose Source",
    caption: "Smart ranking of every copy for your TV and soundbar, in under a second.",
    width: 1536,
    height: 864,
    alt: "Choose Source dialog on Velvet TV listing five versions of a film: a 4K release highlighted as Optical native, a 7.1 surround release labeled Heavy for optical, and a 1080p release labeled Audio unverified.",
  },
  {
    name: "detail-trailer",
    label: "Detail",
    caption: "Year, runtime, end time, and the trailer next to it.",
    width: 1920,
    height: 1080,
    alt: "Detail view for a film: its title, one line with year, rating, runtime and end time, a synopsis, a Resume button beside Choose Source, Mute Trailer and Save, and the official trailer playing at the right with sound on.",
  },
  {
    name: "playback-osd",
    label: "Playback",
    caption: "Controls sit at the edges and stay out of the picture.",
    width: 1920,
    height: 1080,
    alt: "Playback controls over a sunset scene: title and episode at the top, a slim progress bar and five buttons at the bottom, leaving the middle of the picture clear.",
  },
  {
    name: "settings-subtitles",
    label: "Subtitles",
    caption: "Four caption styles with a live preview.",
    width: 1920,
    height: 1080,
    alt: "Velvet Subtitles settings screen showing Minimal, Glass, Cinema, and High Contrast caption styles with a live preview.",
  },
];

/** Bump when any capture under /assets/screens changes, so browsers drop the cached copy. */
const SCREENS_VERSION = "9";

function shot(name: string): string {
  return `/assets/screens/${name}.webp?v=${SCREENS_VERSION}`;
}

/** Width of the phone-sized copy scripts/sync-assets.sh renders for each hero capture. */
const REEL_SMALL_WIDTH = 960;

function reelSrcset(slide: { name: string; width: number }): string {
  return `/assets/screens/${slide.name}-${REEL_SMALL_WIDTH}.webp?v=${SCREENS_VERSION} ${REEL_SMALL_WIDTH}w, ${shot(slide.name)} ${slide.width}w`;
}

/**
 * How wide the hero TV is drawn. The phone value is deliberately low (the TV is about 350px
 * there): it makes every phone, up to a 4x screen, pick the 960px copy, which is already sharper
 * than the slot can show. Tablets and desktops get the true width and so the full capture.
 */
const REEL_SIZES = "(max-width: 640px) 240px, (max-width: 1099px) calc(100vw - 56px), 1040px";

/** Splits a Downloader code for reading off a TV: 6 digits as 3+3, 7 as 3+4, 8 as 4+4. */
export function groupCode(code: string): string {
  if (code.length < 6 || code.length > 8) return code;
  const head = code.length === 8 ? 4 : 3;
  return `${code.slice(0, head)} ${code.slice(head)}`;
}

/**
 * Marks where a command line may wrap on a narrow screen: after a slash in a path or URL, and
 * never inside a flag or a hyphenated name, so `--skill` cannot be left as `--` and `skill`.
 * Copying uses the untouched text in data-copy-text.
 */
function wrappable(line: string): Markup {
  const out = line.split(/( +)/).map((token) => {
    if (token.trim() === "") return token;
    return token
      .split("/")
      .map((segment, index) => {
        const text = segment.includes("-") && segment.length <= 28 ? `<span class="nowrap">${escapeHtml(segment)}</span>` : escapeHtml(segment);
        return index === 0 ? text : `/${segment === "" ? "" : "<wbr>"}${text}`;
      })
      .join("");
  });
  return trusted(out.join(""));
}

function command(id: string, label: string, text: string): Markup {
  // One block per command line: long lines wrap with a hanging indent instead of hiding off-screen.
  const lines = text.split("\n").map((line) => html`<span class="cmd-line">${wrappable(line)}</span>`);
  return html`<div class="cmd">
      <pre id="${id}" tabindex="0" aria-label="${label}" data-copy-text="${text}"><code>${lines}</code></pre>
      <button type="button" class="copy" data-copy="${id}" aria-label="Copy: ${label}">Copy</button>
    </div>`;
}

export function renderHome(model: HomeModel): string {
  const host = new URL(model.origin).host;
  const skillUrl = `${model.repoUrl}/blob/master/skills/velvet-setup/SKILL.md`;
  const profileSkillUrl = `${model.repoUrl}/blob/master/skills/velvet-profile/SKILL.md`;
  const cloneUrl = `${model.repoUrl}.git`;

  const nav = html`<ul class="nav-links">
      <li class="nav-wide"><a href="#features">Why Velvet</a></li>
      <li class="nav-wide"><a href="/for">Your setup</a></li>
      <li class="nav-wide"><a href="/away">Away</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
      <li><a class="button button-primary nav-cta" href="#install">Install Velvet</a></li>
    </ul>`;

  const main = html`<section class="hero" aria-labelledby="hero-title">
  <div class="wrap">
    <div class="hero-copy">
      <p class="caps hero-kicker">V1 Preview <span class="dot" aria-hidden="true">·</span> Free &amp; open source</p>
      <h1 id="hero-title">Fast home cinema <span class="hero-line">on every screen.</span></h1>
      <p class="hero-lede">Menus run at 60 fps and the right 4K stream starts on the first try, even on a cheap streaming stick. Run Velvet once on a computer at home and every TV, phone, and laptop connects to it.</p>
      <p class="hero-actions">
        <a class="button button-primary button-hero" href="#install">Install Velvet</a>
        <a class="button button-hero" href="${model.repoUrl}">View on GitHub</a>
      </p>
    </div>
    <figure class="hero-stage" data-hero-stage>
      <div class="tv-frame" data-reel>
        ${REEL.map((slide, index) =>
          index === 0
            ? html`<img class="tv-img is-active" data-hero-tv data-reel-slide src="${shot(slide.name)}" srcset="${reelSrcset(slide)}" sizes="${REEL_SIZES}" width="${slide.width}" height="${slide.height}" alt="${slide.alt}" fetchpriority="high">`
            : html`<img class="tv-img" data-reel-slide data-src="${shot(slide.name)}" data-srcset="${reelSrcset(slide)}" sizes="${REEL_SIZES}" width="${slide.width}" height="${slide.height}" alt="${slide.alt}" decoding="async" hidden>`,
        )}
      </div>
      <div class="phone-float">
        <div class="phone-screen-stack">
          <img class="phone-img is-active" src="${shot("web-remote-compact")}" width="780" height="1688" alt="Velvet Phone Remote in Velvet Oxblood, showing In the Mood for Love playing in the living room above the felt Velvet Pad touchpad.">
        </div>
      </div>
      <figcaption class="stage-caption">
        <span class="reel-dots" data-reel-dots hidden>${REEL.map(
          (slide, index) => html`<button type="button" class="reel-dot${index === 0 ? " is-active" : ""}" data-reel-dot aria-label="Show the ${slide.label} screen" aria-pressed="${index === 0 ? "true" : "false"}"><span class="reel-track" aria-hidden="true"><span class="reel-fill"></span></span></button>`,
        )}</span>
        <span class="reel-captions">${REEL.map(
          (slide, index) => html`<span class="reel-caption${index === 0 ? " is-active" : ""}" data-reel-caption${index === 0 ? "" : " hidden"}><span class="caps">${slide.label}</span> ${slide.caption}</span>`,
        )}</span>
      </figcaption>
    </figure>
  </div>
</section>

<section class="section section-tight" id="features" aria-labelledby="features-title">
  <div class="wrap">
    <div class="section-head">
      <h2 id="features-title">One setup for the whole house</h2>
    </div>

    <div class="pillars-grid">
      <article class="pillar-card">
        <h3>Fast on the stick you already own</h3>
        <p>Most TV apps do all their work on a slow stick. Velvet does the heavy work on your home computer and runs a native app on the TV, so menus run at 60 fps and playback starts right away.</p>
      </article>
      <article class="pillar-card">
        <h3>Smart about what it plays</h3>
        <p>Velvet knows what your TV and soundbar can play, so it starts the best 4K HDR copy without guessing and watches upcoming titles with <strong>Release Radar</strong>. Labels show what’s <strong>Optical native</strong>, <strong>Heavy for optical</strong>, or <strong>Audio unverified</strong>.</p>
      </article>
      <article class="pillar-card">
        <h3>Works in any browser</h3>
        <p>Open Velvet in Safari or Chrome on a phone or laptop to control the TV, switch <strong>household profiles</strong>, or move playback to that screen with <strong>Watch Here</strong>, <strong>Night mix</strong>, and built-in subtitles.</p>
      </article>
      <article class="pillar-card">
        <h3>Your libraries from anywhere</h3>
        <p>Play local movie folders, Jellyfin, Plex, WebDAV, and streaming sources. Turn on Tailscale to reach your home server from a hotel. <a href="/away">Away guide →</a></p>
      </article>
    </div>

    <ul class="compat-strip" aria-label="Supported devices, platforms, and existing setups">
      <li><strong>TVs</strong> Android TV · Google TV · Fire TV · LG webOS <span class="caps preview-tag">Preview</span></li>
      <li><strong>Browser</strong> Any phone, tablet, or laptop (nothing to install)</li>
      <li><strong>Home computer</strong> Linux, macOS, and Windows</li>
      <li class="compat-links"><strong>Already use</strong> ${guideLinks()}</li>
    </ul>
  </div>
</section>

<section class="section section-last" id="install" aria-labelledby="install-title">
  <div class="wrap">
    <div class="section-head">
      <h2 id="install-title">Install Velvet</h2>
      <p class="section-lede">Install Velvet on a computer that stays on, then open it on your TV or phone. Screens on your Wi-Fi find it on their own.</p>
    </div>

    <div class="tabs install-box" data-tabs>
      <div class="tablist" role="tablist" aria-label="Install method">
        <button type="button" role="tab" id="tab-binary" aria-controls="install-binary" aria-selected="true">Mac, Windows &amp; Linux</button>
        <button type="button" role="tab" id="tab-agent" aria-controls="install-agent" aria-selected="false" tabindex="-1">With an AI agent</button>
        <button type="button" role="tab" id="tab-docker" aria-controls="install-docker" aria-selected="false" tabindex="-1">Docker</button>
        <button type="button" role="tab" id="tab-tv" aria-controls="install-tv" aria-selected="false" tabindex="-1">TVs &amp; phones</button>
      </div>

      <div class="panel" role="tabpanel" id="install-binary" aria-labelledby="tab-binary" tabindex="0">
        <h3 class="panel-title">Mac, Windows &amp; Linux</h3>
        <p>Prebuilt installers for Linux, macOS, and Windows 10/11. The script prints the one command that finishes setup.</p>
        <p class="caps binary-label">Linux &amp; macOS</p>
        ${command("cmd-binary", "Install Velvet on Linux or macOS", `curl -fsSL ${model.origin}/install.sh | bash`)}
        <p class="caps binary-label">Windows 10 / 11 (PowerShell)</p>
        ${command("cmd-binary-win", "Install Velvet on Windows", `irm ${model.origin}/install.ps1 | iex`)}
        <p class="panel-note">Both scripts verify the SHA-256 checksum from GitHub before unpacking. Read <a href="/install.sh">install.sh</a> or <a href="/install.ps1">install.ps1</a> first. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-agent" aria-labelledby="tab-agent" tabindex="0">
        <h3 class="panel-title">With an AI agent</h3>
        <p>Hand the setup to your coding agent. The skill installs Velvet, guides you through connecting your sources, and pairs a TV without ever seeing your keys.</p>
        ${command("cmd-agent", "Add the Velvet setup skill", `npx skills add ${model.repoSlug} --skill velvet-setup -y`)}
        <p class="panel-note">Then ask it to set up Velvet on this machine. <a href="/SKILL.md">Read the playbook it follows</a> (or see it <a href="${skillUrl}">on GitHub</a>). On an unsupported OS, NAS, or TV? Use <a href="/PROFILE.md"><code>velvet-profile</code></a> (<a href="${profileSkillUrl}">GitHub</a>) to generate a redacted hardware dossier for us. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-docker" aria-labelledby="tab-docker" tabindex="0">
        <h3 class="panel-title">Docker</h3>
        <p>For Linux with Docker running. Host networking lets every TV on your Wi-Fi find Velvet on its own. On macOS or Windows, use the Mac, Windows &amp; Linux tab instead.</p>
        ${command(
          "cmd-docker",
          "Start Velvet with Docker Compose",
          `git clone --depth 1 ${cloneUrl} ~/velvet\ncd ~/velvet && mkdir -p config data\nVELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d`,
        )}
        <p class="panel-note">Then add your sources on the setup link this prints:</p>
        ${command("cmd-docker-setup", "Print the setup link", "docker compose exec velvet velvet setup-url")}
        <p class="panel-note"><a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-tv" aria-labelledby="tab-tv" tabindex="0">
        <h3 class="panel-title">TVs &amp; phones</h3>

        <details class="screen-disclosure" name="screen" open>
          <summary>Fire TV, Google TV &amp; Android TV</summary>
          <div class="screen-disclosure-body">
            <p>For Google TV and Android TV on Android 9 or newer, and Fire TV on Fire OS 7 or newer. The address below always serves the newest signed APK.</p>
            <div class="tv-grid">
              <div class="tv-col">
                <p class="caps tv-label">With Downloader</p>
                <ol class="steps">
                  <li>Install <strong>Downloader</strong> by AFTVnews from the Appstore or Google Play.</li>
                  <li>Allow it to install unknown apps when the TV asks.</li>
                  <li>Enter the code, or type the address.</li>
                </ol>
                <dl class="tv-code">
                  <div>
                    <dt class="caps">Downloader code</dt>
                    ${
                      model.downloaderCode
                        ? html`<dd class="code-digits" id="downloader-code">${groupCode(model.downloaderCode)}</dd>`
                        : html`<dd class="code-pending" id="downloader-code">Coming soon</dd>`
                    }
                  </div>
                  <div>
                    <dt class="caps">Address</dt>
                    <dd class="tv-url"><span id="apk-url">${host}/apk</span> <button type="button" class="copy copy-inline" data-copy="apk-url" aria-label="Copy the APK address">Copy</button></dd>
                  </div>
                </dl>
              </div>
              <div class="tv-col">
                <p class="caps tv-label">Over ADB</p>
                <p>With ADB debugging switched on in the TV’s developer options:</p>
                ${command(
                  "cmd-adb",
                  "Sideload the APK over ADB",
                  `curl -fsSLo velvet-tv.apk ${model.origin}/apk\nadb connect <tv-ip>:5555\nadb install -r velvet-tv.apk`,
                )}
              </div>
            </div>
          </div>
        </details>

        <details class="screen-disclosure" name="screen">
          <summary>LG webOS TVs <span class="caps preview-tag">Preview</span></summary>
          <div class="screen-disclosure-body">
            <p>An early preview for LG TVs on webOS 6 or newer. With Developer Mode switched on, sideload it from a computer:</p>
            ${command(
              "cmd-webos",
              "Sideload Velvet onto an LG webOS TV",
              `git clone --depth 1 ${cloneUrl} ~/velvet\ncd ~/velvet && curl -fsSLo velvet-webos.ipk ${model.repoUrl}/releases/latest/download/velvet-webos.ipk\nbash scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv <tv-ip>`,
            )}
          </div>
        </details>

        <details class="screen-disclosure" name="screen">
          <summary>Phone, tablet, or laptop</summary>
          <div class="screen-disclosure-body">
            <p>Nothing to install. Scan the pairing code on your TV, or open your home computer’s Velvet address in Safari or Chrome to control the TV or watch there. Away from home? <a href="/away">Open the away guide</a>.</p>
          </div>
        </details>
      </div>
    </div>
  </div>
</section>`;

  return layout({
    title: "Velvet · Fast home cinema on every screen.",
    description:
      "Run Velvet once on a computer at home. Fast, free, open-source 4K playback on every TV, phone, and laptop in the house or away.",
    path: "/",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-home",
    sponsorsUrl: model.sponsorsUrl,
    nav,
    main,
  });
}
