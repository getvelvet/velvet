import type { FeatureCounts, FeatureKey } from "../db.ts";
import { escapeHtml, html, trusted, type Markup } from "./html.ts";
import { layout } from "./layout.ts";

export interface HomeModel {
  origin: string;
  repoUrl: string;
  repoSlug: string;
  sponsorsUrl: string;
  /** Validated Downloader code (digits only), or null while it has not been minted. */
  downloaderCode: string | null;
  counts: FeatureCounts;
  turnstileSiteKey: string | null;
  /** Result of a no-JavaScript form post, echoed once. */
  notice: "thanks" | "error" | null;
}

const SWATCHES: { key: string; name: string }[] = [
  { key: "oxblood", name: "Velvet Oxblood" },
  { key: "ochre", name: "Warm Ochre" },
  { key: "teal", name: "Deep Teal" },
  { key: "bottle", name: "Bottle Green" },
  { key: "rust", name: "Terracotta Rust" },
];

export const TRACKS: { key: FeatureKey; title: string; line: string }[] = [
  { key: "tvos", title: "Apple TV", line: "The living-room app, built natively for Apple TV." },
  { key: "play_store", title: "Google Play updates", line: "A Play Store listing, so Google TV keeps itself up to date." },
  // `media_adapters` (Jellyfin, Plex, WebDAV) shipped, so it moved to SHIPPED_V1. The key stays in
  // FEATURE_KEYS because its votes live in D1; it is simply no longer offered here.
  { key: "cloud_relay", title: "Away from home", line: "An optional relay for reaching your home library when you travel." },
];

const SHIPPED_V1: { label: string; detail: string }[] = [
  { label: "Phone Watch Here & Night mix", detail: "Keep watching in Safari or Chrome, with a clear-voices mix for late nights." },
  { label: "Built-in subtitles", detail: "Subtitles inside your movie files just work the moment you turn them on." },
  { label: "LG TV preview", detail: "An early living-room preview for LG webOS TVs." },
  { label: "Your own movie folders", detail: "Play folders on Linux, macOS, and Windows beside your streaming sources." },
  { label: "Jellyfin, Plex & WebDAV libraries", detail: "Play from a Jellyfin, Plex, or WebDAV server you already run." },
  { label: "Saved list", detail: "Save a title for later from the TV or your phone. One list for the whole house." },
  { label: "Anime & optional wrestling", detail: "Series and seasons organized automatically, plus spoiler-free wrestling if you turn it on." },
  { label: "Living-room captions", detail: "Minimal, Glass, Cinema, and High Contrast caption styles with a live preview." },
];

/** Bump when any capture under /assets/screens changes, so browsers drop the cached copy. */
const SCREENS_VERSION = "9";

function shot(name: string): string {
  return `/assets/screens/${name}.webp?v=${SCREENS_VERSION}`;
}

/** Splits a Downloader code for reading off a TV: 6 digits as 3+3, 7 as 3+4, 8 as 4+4. */
function groupCode(code: string): string {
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

function countLabel(count: number): string {
  return count === 1 ? "1 interested" : `${count} interested`;
}

export function renderHome(model: HomeModel): string {
  const host = new URL(model.origin).host;
  const skillUrl = `${model.repoUrl}/blob/master/skills/velvet-setup/SKILL.md`;
  const cloneUrl = `${model.repoUrl}.git`;

  const nav = html`<ul class="nav-links">
      <li class="nav-wide"><a href="#features">Features</a></li>
      <li class="nav-wide"><a href="#gallery">Screens</a></li>
      <li class="nav-wide"><a href="#roadmap">Roadmap</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
      <li><a class="button button-primary nav-cta" href="#install">Install Velvet</a></li>
    </ul>`;

  const main = html`<section class="hero" aria-labelledby="hero-title">
  <div class="wrap">
    <div class="hero-copy">
      <p class="caps hero-kicker">V1 Preview <span class="dot" aria-hidden="true">·</span> Free &amp; open source</p>
      <h1 id="hero-title">Press play. <span class="hero-line">It just starts.</span></h1>
      <p class="hero-lede">Velvet is a private home cinema you run on a computer you already own. It checks what your TV and soundbar can play, then picks the version of the film that fits, so you don’t have to.</p>
      <p class="hero-actions">
        <a class="button button-primary button-hero" href="#install">Install Velvet</a>
        <a class="button button-hero" href="${model.repoUrl}">View on GitHub</a>
      </p>
    </div>
    <figure class="hero-stage" data-hero-stage>
      <div class="tv-frame">
        <img class="tv-img" data-hero-tv src="${shot("browse")}" width="1920" height="1080" alt="Velvet on a TV: the Movies wall with Trending selected, a six-poster row, and one details line for the focused film reading 2026, PG-13, 2h 32m, ends at 11:14 PM." fetchpriority="high">
      </div>
      <div class="phone-float" data-hero-phone data-remote-prefix="/assets/screens/remote-" data-remote-suffix=".webp?v=${SCREENS_VERSION}">
        <div class="phone-screen-stack">
          <img class="phone-img is-active" data-phone-active src="${shot("web-remote-compact")}" width="780" height="1688" alt="Velvet Phone Remote in Velvet Oxblood, showing In the Mood for Love playing in the living room above the felt Velvet Pad touchpad.">
        </div>
      </div>
      <figcaption class="stage-caption">Real captures. That phone is the remote, with nothing to install.</figcaption>
    </figure>
  </div>
</section>

<section class="nap-band" id="swatch-book" aria-labelledby="band-title">
  <div class="deboss-bg" aria-hidden="true">velvet</div>
  <div class="wrap band-grid">
    <div class="band-text">
      <h2 id="band-title" class="band-title">The couch, not the curtain.</h2>
      <p class="band-copy">Velvet is soft, quiet, and out of the way. Whatever you’re watching dyes the remote in your hand from a book of five velvets, and it settles back to Oxblood when you stop.</p>
    </div>
    <div class="swatch-panel" data-swatch-book>
      <div class="swatch-head">
        <span class="caps swatch-kicker">Swatch Book</span>
        <span class="swatch-active" id="activeDyeLabel" aria-hidden="true">${SWATCHES.map(
          (swatch) => html`<span class="swatch-active-name" data-for-dye="${swatch.key}">${swatch.name}</span>`,
        )}</span>
      </div>
      <fieldset class="swatch-group">
        <legend class="sr-only">Choose a Velvet upholstery dye</legend>
        ${SWATCHES.map(
          (swatch, index) => html`<div class="swatch-item">
          <input class="sr-only swatch-radio" type="radio" name="dye" id="dye-${swatch.key}" value="${swatch.key}" data-dye-name="${swatch.name}"${index === 0 ? " checked" : ""}>
          <label class="swatch-chip swatch-${swatch.key}" for="dye-${swatch.key}"><span class="sr-only">${swatch.name}</span></label>
        </div>`,
        )}
      </fieldset>
      <p class="swatch-hint">Tap a swatch. The remote follows.</p>
    </div>
  </div>
</section>

<section class="section" id="features" aria-labelledby="features-title">
  <div class="wrap">
    <div class="section-head">
      <p class="caps section-kicker">Smart about your living room</p>
      <h2 id="features-title">Surround sound on the first try.</h2>
      <p class="section-lede">Velvet knows what your TV and soundbar can actually play, so you never get silent audio, surprise stuttering, or a guessing game over which file to pick.</p>
    </div>

    <div class="proof-split">
      <figure class="screen proof-screen">
        <img src="${shot("source-picker")}" width="1536" height="864" loading="lazy" alt="Choose Source dialog on Velvet TV listing five versions of a film: a 4K release highlighted as Optical native, a 7.1 surround release labeled Heavy for optical, and a 1080p release labeled Audio unverified.">
        <figcaption class="caps">Choose Source <span class="dot" aria-hidden="true">·</span> Matched to your TV and soundbar</figcaption>
      </figure>
      <dl class="truth-list">
        <div class="truth-row">
          <dt>Optical native</dt>
          <dd>Plays in full surround over your soundbar’s optical cable.</dd>
        </div>
        <div class="truth-row">
          <dt>Heavy for optical</dt>
          <dd>Great picture, but more sound than that cable can carry. Velvet tells you before you press play.</dd>
        </div>
        <div class="truth-row">
          <dt>Audio unverified</dt>
          <dd>Velvet couldn’t confirm the sound on this one, so it says so instead of guessing.</dd>
        </div>
      </dl>
    </div>

    <div class="pillars-grid">
      <article class="pillar-card">
        <h3>Picks the right version</h3>
        <p>Velvet ranks every version of a film for your TV and sound system and starts the best one. The picture plays untouched, in 4K HDR when your TV supports it.</p>
      </article>
      <article class="pillar-card">
        <h3>Take the movie to bed</h3>
        <p>Open Velvet in your phone’s browser. Pick up at the second the TV left off, and switch on Night mix so voices stay clear while the house sleeps.</p>
      </article>
      <article class="pillar-card">
        <h3>Your films, your way</h3>
        <p>Play the movie files you already own, from a folder or your Jellyfin or Plex server, beside your streaming sources. Subtitles work the moment you turn them on.</p>
      </article>
      <article class="pillar-card">
        <h3>Anime and wrestling, sorted</h3>
        <p>Anime shelves organize themselves by series and season. Wrestling is spoiler-free if you want it and hidden if you don’t.</p>
      </article>
    </div>
  </div>
</section>

<section class="section" id="gallery" aria-labelledby="gallery-title">
  <div class="wrap">
    <div class="section-head">
      <p class="caps section-kicker">Real screens</p>
      <h2 id="gallery-title">Take a look around.</h2>
      <p class="section-lede">Every picture here is a capture of Velvet running. Nothing is mocked up.</p>
    </div>
    <div class="gallery-plates">
      <figure class="screen gallery-lead">
        <img src="${shot("detail-trailer")}" width="1920" height="1080" loading="lazy" alt="Detail view for a film: its title, one line with year, rating, runtime and end time, a synopsis, a Resume button beside Choose Source, Mute Trailer and Save, and the official trailer playing at the right with sound on.">
        <figcaption><span class="caps">Detail <span class="dot" aria-hidden="true">·</span> Inline trailer</span> One title, one line of details, and the time it ends. The trailer plays beside it, with a mute button if you’d rather it stayed quiet.</figcaption>
      </figure>
      <div class="gallery-pair">
        <figure class="screen">
          <img src="${shot("playback-osd")}" width="1920" height="1080" loading="lazy" alt="Playback controls over a sunset scene: title and episode at the top, a slim progress bar and five buttons at the bottom, leaving the middle of the picture clear.">
          <figcaption><span class="caps">Playback <span class="dot" aria-hidden="true">·</span> Clear picture</span> Controls keep to the edges so the middle of the picture stays clear.</figcaption>
        </figure>
        <figure class="screen">
          <img src="${shot("settings-subtitles")}" width="1920" height="1080" loading="lazy" alt="Velvet Subtitles settings screen showing Minimal, Glass, Cinema, and High Contrast caption styles with a live preview.">
          <figcaption><span class="caps">Subtitles <span class="dot" aria-hidden="true">·</span> Four living-room styles</span> Minimal, Glass, Cinema, and High Contrast captions with a live preview.</figcaption>
        </figure>
      </div>
    </div>
  </div>
</section>

<section class="section" id="platforms" aria-labelledby="platforms-title">
  <div class="wrap">
    <div class="section-head">
      <p class="caps section-kicker">Every screen in the house</p>
      <h2 id="platforms-title">One home. Every screen.</h2>
      <p class="section-lede">Run Velvet on a computer you already own, then watch on your TV, phone, or laptop.</p>
    </div>

    <ul class="platform-grid">
      <li class="platform-cell">
        <div class="platform-top">
          <h3>Android TV</h3>
          <span class="caps platform-status">Ready</span>
        </div>
        <p>Fast living-room app built for 4K HDR TVs.</p>
      </li>
      <li class="platform-cell">
        <div class="platform-top">
          <h3>Google TV</h3>
          <span class="caps platform-status">Ready</span>
        </div>
        <p>The same living-room app, on Google TV sets and streamers.</p>
      </li>
      <li class="platform-cell">
        <div class="platform-top">
          <h3>Fire TV</h3>
          <span class="caps platform-status">Ready</span>
        </div>
        <p>For Fire TV sticks, cubes, and TVs on Fire OS 7 or newer.</p>
      </li>
      <li class="platform-cell">
        <div class="platform-top">
          <h3>LG TVs</h3>
          <span class="caps platform-status">Preview</span>
        </div>
        <p>An early preview for LG TVs on webOS 6 or newer.</p>
      </li>
      <li class="platform-cell">
        <div class="platform-top">
          <h3>Phone &amp; laptop</h3>
          <span class="caps platform-status">No install</span>
        </div>
        <p>Open Velvet in any browser to watch, or to drive the TV.</p>
      </li>
      <li class="platform-cell">
        <div class="platform-top">
          <h3>Mac · Windows · Linux</h3>
          <span class="caps platform-status">Runs Velvet</span>
        </div>
        <p>Runs quietly in the background on a computer you already own.</p>
      </li>
    </ul>
  </div>
</section>

<section class="section" id="install" aria-labelledby="install-title">
  <div class="wrap">
    <div class="section-head">
      <p class="caps section-kicker">Get started</p>
      <h2 id="install-title">Install Velvet</h2>
      <p class="section-lede">Start Velvet on a computer that stays on, then open it on your TV or phone. Screens on the same Wi-Fi find it on their own.</p>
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
        <p>Prebuilt installers for Linux, macOS, and Windows 10/11. When the script finishes, it prints the command to enable background startup.</p>
        <p class="caps binary-label">Linux &amp; macOS</p>
        ${command("cmd-binary", "Install Velvet on Linux or macOS", `curl -fsSL ${model.origin}/install.sh | bash`)}
        <p class="caps binary-label">Windows 10 / 11 (PowerShell)</p>
        ${command("cmd-binary-win", "Install Velvet on Windows", `irm ${model.origin}/install.ps1 | iex`)}
        <p class="panel-note">Both scripts verify the SHA-256 checksum from GitHub before unpacking. Read <a href="/install.sh">install.sh</a> or <a href="/install.ps1">install.ps1</a> first. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-agent" aria-labelledby="tab-agent" tabindex="0">
        <h3 class="panel-title">With an AI agent</h3>
        <p>Hand the setup to your coding agent. The skill installs Velvet, guides you through connecting your sources, and pairs a TV without ever seeing your keys.</p>
        ${command("cmd-agent", "Add the Velvet setup skill", `npx skills add ${model.repoSlug} --skill velvet-setup`)}
        <p class="panel-note">Then ask it to set up Velvet on this machine. <a href="${skillUrl}">Read the playbook it follows</a>. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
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
              `git clone --depth 1 ${cloneUrl} ~/velvet\ncd ~/velvet && bash scripts/sideload-webos.sh --tv <tv-ip>`,
            )}
          </div>
        </details>

        <details class="screen-disclosure" name="screen">
          <summary>Phone, tablet, or laptop</summary>
          <div class="screen-disclosure-body">
            <p>Nothing to install. Scan the pairing code on your TV, or open your home computer’s Velvet address in Safari or Chrome for the remote, Browse wall, and bedside player.</p>
          </div>
        </details>
      </div>
    </div>
  </div>
</section>

<section class="section" id="roadmap" aria-labelledby="roadmap-title">
  <div class="wrap">
    <div class="section-head">
      <p class="caps section-kicker">Roadmap</p>
      <h2 id="roadmap-title">What should come next?</h2>
      <p class="section-lede">Three ideas are on the table. None is promised. Mark the ones you’d use.</p>
    </div>

    ${model.notice === "thanks" ? html`<p class="notice notice-ok" role="status">Noted. Thank you.</p>` : ""}
    ${model.notice === "error" ? html`<p class="notice notice-error" role="alert">That didn’t go through. Try again in a moment.</p>` : ""}
    <form class="probe" method="post" action="/api/probe/vote" data-probe ${model.turnstileSiteKey ? html`data-sitekey="${model.turnstileSiteKey}"` : ""}>
      <ul class="tracks">
        ${TRACKS.map(
          (track) => html`<li class="track">
          <div class="track-text">
            <h3 id="track-${track.key}">${track.title}</h3>
            <p id="track-${track.key}-line">${track.line}</p>
            <p class="caps track-count" data-count="${track.key}" ${model.counts[track.key] > 0 ? "" : "hidden"}>${countLabel(model.counts[track.key])}</p>
          </div>
          <label class="toggle">
            <input type="checkbox" name="feature_keys" value="${track.key}" aria-labelledby="track-${track.key}" aria-describedby="track-${track.key}-line">
            <span class="toggle-face" aria-hidden="true"><span class="toggle-off">I’d use this</span><span class="toggle-on">Counted</span></span>
          </label>
        </li>`,
        )}
      </ul>
      <div class="notify">
        <label for="notify-email">Want one email when a feature you marked ships? Optional.</label>
        <div class="notify-row">
          <input type="email" id="notify-email" name="email" autocomplete="email" inputmode="email" maxlength="254" placeholder="you@example.com" spellcheck="false">
          <button type="submit" class="button">Send</button>
        </div>
        <p class="notify-hint">Stored with your marks, used for that one note, never shared.</p>
        <div class="turnstile-slot" data-turnstile-slot></div>
        ${model.turnstileSiteKey ? html`<noscript><p class="notice notice-error">The human check needs JavaScript. Switch it on for this page to send your marks.</p></noscript>` : ""}
        <p class="probe-status" data-probe-status role="status" aria-live="polite"></p>
      </div>
    </form>

    <div class="shipped-ledger">
      <p class="caps shipped-heading">Shipped in V1 Preview</p>
      <ul class="shipped-list">
        ${SHIPPED_V1.map((item) => html`<li><strong>${item.label}</strong> — ${item.detail}</li>`)}
      </ul>
    </div>
  </div>
</section>

<section class="section section-last" id="support" aria-labelledby="support-title">
  <div class="wrap">
    <div class="community-box">
      <div class="community-copy">
        <p class="caps section-kicker">Built in the open</p>
        <h2 id="support-title">Free, and staying free.</h2>
        <p class="section-lede">Velvet is open-source software built in the open. No Velvet account, no Velvet subscription. If it earns a place in your living room, sponsoring helps keep the work going.</p>
        <p class="support-links">
          <a href="${model.repoUrl}/blob/master/docs/ARCHITECTURE.md">How it works</a>
          <span class="dot" aria-hidden="true">·</span>
          <a href="${model.repoUrl}/blob/master/LICENSE">License</a>
          <span class="dot" aria-hidden="true">·</span>
          <a href="${model.repoUrl}/blob/master/docs/legal/TRADEMARK.md">Trademark policy</a>
        </p>
      </div>
      <p class="community-actions">
        <a class="button button-primary" href="${model.sponsorsUrl}">Sponsor on GitHub</a>
        <a class="button" href="/cla">Contribute code</a>
      </p>
    </div>
  </div>
</section>`;

  return layout({
    title: "Velvet · Press play. It just starts.",
    description:
      "Velvet is a free, private home cinema you run on a computer you already own. It picks the version of each film your TV and soundbar can actually play. For Android TV, Google TV, and Fire TV, with an LG preview and a phone remote.",
    path: "/",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-home",
    turnstile: model.turnstileSiteKey !== null,
    nav,
    main,
  });
}
