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

export const TRACKS: { key: FeatureKey; title: string; line: string }[] = [
  { key: "tvos", title: "Apple TV / tvOS", line: "A native tvOS client on the same brain." },
  { key: "play_store", title: "Google Play auto-updates", line: "A Play Store listing, so Google TV keeps itself current." },
  { key: "media_adapters", title: "Jellyfin / Plex / WebDAV adapters", line: "Play from a library you already host, beside your debrid sources." },
  { key: "cloud_relay", title: "Velvet Cloud Relay", line: "An optional hosted relay for reaching your brain away from home." },
];

function groupCode(code: string): string {
  return code.length === 6 ? `${code.slice(0, 3)} ${code.slice(3)}` : code;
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
      <li class="nav-wide"><a href="#architecture">Architecture</a></li>
      <li><a href="#install">Install</a></li>
      <li class="nav-wide"><a href="#gallery">Gallery</a></li>
      <li class="nav-wide"><a href="#roadmap">Roadmap</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
    </ul>`;

  const main = html`<section class="hero" aria-labelledby="hero-title">
  <div class="hero-drape" aria-hidden="true"></div>
  <div class="wrap hero-inner">
    <p class="caps hero-eyebrow">Self-hosted <span class="dot">·</span> Android TV &amp; Fire TV<span class="eyebrow-wide"> <span class="dot">·</span> Open source</span></p>
    <h1 id="hero-title">Private living-room cinema. <span class="hero-line">Zero transcode, pure signal.</span></h1>
    <p class="hero-lede">Velvet is a streaming engine you host yourself. An always-on brain finds the stream your TV can play natively, and a thin TV client hands it straight to the hardware decoder.</p>
    <p class="hero-actions">
      <a class="button button-primary" href="#install">Install</a>
      <a class="button" href="${model.repoUrl}">View on GitHub</a>
    </p>
    <figure class="screen hero-screen">
      <img src="/assets/screens/browse.webp" width="1920" height="1080" alt="Velvet on a TV: the Movies wall with Trending selected, a six-poster row, and one metadata line reading 2026, PG-13, 2h 45m, ends at 12:27 AM." fetchpriority="high">
      <figcaption class="caps">Browse <span class="dot">·</span> Captured from the TV engine at 1920 × 1080</figcaption>
    </figure>
  </div>
</section>

<section class="section" id="architecture" aria-labelledby="architecture-title">
  <div class="wrap">
    <p class="caps">Architecture</p>
    <h2 id="architecture-title">One brain in the house. Thin screens around it.</h2>
    <div class="facts">
      <div class="fact">
        <p class="caps fact-label">Brain</p>
        <h3>Always-on Brain</h3>
        <p>A headless Rust service on a machine you already leave running. It keeps catalogs warm, ranks every stream for each TV’s real codec and audio path, and syncs watch state across the house.</p>
      </div>
      <div class="fact">
        <p class="caps fact-label">Television</p>
        <h3>Thin Zig/GLES TV Engine</h3>
        <p>A native client for Android TV, Google TV, and Fire TV. The interface floats over the hardware decoder, so 4K HDR and Dolby Vision arrive untouched. Nothing is transcoded.</p>
      </div>
      <div class="fact">
        <p class="caps fact-label">Phone</p>
        <h3>Phone Remote &amp; Bedside Catch</h3>
        <p>The remote is a page your brain serves on your own network: <span class="nowrap">D-pad</span>, search, send to TV. The Catch hands a film from the TV to your phone at the same second, and back again.</p>
      </div>
      <div class="fact">
        <p class="caps fact-label">License</p>
        <h3>Open Source</h3>
        <p>AGPLv3 for the brain and the clients. The plugin interface, the WIT ABI, is MIT, so anyone can write a provider plugin and license it as they choose.</p>
      </div>
    </div>
  </div>
</section>

<section class="section" id="install" aria-labelledby="install-title">
  <div class="wrap">
    <p class="caps">Install</p>
    <h2 id="install-title">Four ways in.</h2>
    <p class="section-lede">Start the brain on an always-on machine, then put the app on a TV. The TV finds the brain by itself on the same network.</p>

    <div class="tabs" data-tabs>
      <div class="tablist" role="tablist" aria-label="Install method">
        <button type="button" role="tab" id="tab-agent" aria-controls="install-agent" aria-selected="true">Agent Skill</button>
        <button type="button" role="tab" id="tab-docker" aria-controls="install-docker" aria-selected="false" tabindex="-1">Docker</button>
        <button type="button" role="tab" id="tab-binary" aria-controls="install-binary" aria-selected="false" tabindex="-1">Binary</button>
        <button type="button" role="tab" id="tab-tv" aria-controls="install-tv" aria-selected="false" tabindex="-1">TV App</button>
      </div>

      <div class="panel" role="tabpanel" id="install-agent" aria-labelledby="tab-agent" tabindex="0">
        <h3 class="panel-title">Agent Skill</h3>
        <p>Hand the whole setup to your coding agent. The skill installs the brain, connects your providers, and pairs a TV, and it never sees your API keys.</p>
        ${command("cmd-agent", "Add the Velvet setup skill", `npx skills add ${model.repoSlug} --skill velvet-setup`)}
        <p class="panel-note">Then ask it to set up Velvet on this machine. <a href="${skillUrl}">Read the playbook it follows</a>.</p>
      </div>

      <div class="panel" role="tabpanel" id="install-docker" aria-labelledby="tab-docker" tabindex="0">
        <h3 class="panel-title">Docker</h3>
        <p>For Linux with Docker running. Host networking lets every TV find the brain over mDNS.</p>
        ${command(
          "cmd-docker",
          "Start the brain with Docker Compose",
          `git clone --depth 1 ${cloneUrl} ~/velvet\ncd ~/velvet && mkdir -p config data\nVELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d`,
        )}
        <p class="panel-note">Then add your provider keys on the page this prints:</p>
        ${command("cmd-docker-setup", "Print the setup link", "docker compose exec velvet velvet setup-url")}
      </div>

      <div class="panel" role="tabpanel" id="install-binary" aria-labelledby="tab-binary" tabindex="0">
        <h3 class="panel-title">Binary</h3>
        <p>For Linux on x86_64 or arm64, and macOS on Apple silicon.</p>
        ${command("cmd-binary", "Install the prebuilt brain", `curl -fsSL ${model.origin}/install.sh | bash`)}
        <p class="panel-note">The script downloads the release and <code>SHA256SUMS.txt</code> from GitHub, and stops before unpacking unless the SHA-256 checksum matches. <a href="/install.sh">Read it first</a>. It ends by printing the three commands that start the service.</p>
      </div>

      <div class="panel" role="tabpanel" id="install-tv" aria-labelledby="tab-tv" tabindex="0">
        <h3 class="panel-title">TV App</h3>
        <p>For Fire TV and Google TV on Android 9 or newer. The address below always serves the newest signed APK.</p>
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
    </div>
  </div>
</section>

<section class="section" id="gallery" aria-labelledby="gallery-title">
  <div class="wrap">
    <p class="caps">From the projection room</p>
    <h2 id="gallery-title">The films bring the color.</h2>
    <p class="section-lede">Every picture here is a capture of the software running. Nothing is mocked up.</p>
    <div class="gallery">
      <div class="gallery-main">
        <figure class="screen">
          <img src="/assets/screens/detail-trailer.webp" width="1920" height="1080" loading="lazy" alt="Detail view for a film: title, year and end time, a synopsis, Resume and Choose Source buttons, and the official trailer playing muted at the right.">
          <figcaption><span class="caps">Detail <span class="dot">·</span> Inline trailer</span> One title, one line of metadata, and the time it ends. The trailer plays muted beside it until you ask for sound.</figcaption>
        </figure>
        <figure class="screen">
          <img src="/assets/screens/playback-osd.webp" width="1920" height="1080" loading="lazy" alt="Playback controls over a sunset scene: title and episode at the top with the line 4K, Dolby Vision, HEVC, EAC-3 5.1, a slim progress bar and five buttons at the bottom.">
          <figcaption><span class="caps">Playback <span class="dot">·</span> Transparent OSD</span> Controls keep to the edges and the middle of the picture stays clear. The spec line reports the stream as it is.</figcaption>
        </figure>
      </div>
      <figure class="screen gallery-phone">
        <img src="/assets/screens/web-remote-compact.webp" width="780" height="1688" loading="lazy" alt="The phone remote: the connected TV’s name, a search field, a round D-pad with OK in the middle, and Back, Home, and Trailer keys.">
        <figcaption><span class="caps">Phone Remote</span> Served by your own brain at <code>/remote</code>. Nothing to install, <span class="nowrap">D-pad</span> under your thumb.</figcaption>
      </figure>
    </div>
  </div>
</section>

<section class="section" id="roadmap" aria-labelledby="roadmap-title">
  <div class="wrap split">
    <div class="split-head">
      <p class="caps">Roadmap</p>
      <h2 id="roadmap-title">What should come next?</h2>
      <p class="section-lede">Four tracks are being weighed. None is promised. Mark the ones you would use. The counts help set the order.</p>
    </div>
    <div class="split-body">
    ${model.notice === "thanks" ? html`<p class="notice notice-ok" role="status">Noted. Thank you.</p>` : ""}
    ${model.notice === "error" ? html`<p class="notice notice-error" role="alert">That didn’t go through. Try again in a moment.</p>` : ""}
    <form class="probe" method="post" action="/api/probe/vote" data-probe ${model.turnstileSiteKey ? html`data-sitekey="${model.turnstileSiteKey}"` : ""}>
      <ul class="tracks">
        ${TRACKS.map(
          (track) => html`<li class="track">
          <div class="track-text">
            <h3 id="track-${track.key}">${track.title}</h3>
            <p id="track-${track.key}-line">${track.line}</p>
            <p class="track-count" data-count="${track.key}" ${model.counts[track.key] > 0 ? "" : "hidden"}>${countLabel(model.counts[track.key])}</p>
          </div>
          <label class="toggle">
            <input type="checkbox" name="feature_keys" value="${track.key}" aria-labelledby="track-${track.key}" aria-describedby="track-${track.key}-line">
            <span class="toggle-face" aria-hidden="true"><span class="toggle-off">I’d use this</span><span class="toggle-on">Counted</span></span>
          </label>
        </li>`,
        )}
      </ul>
      <div class="notify">
        <label for="notify-email">Want one email when a track you marked ships? Optional.</label>
        <div class="notify-row">
          <input type="email" id="notify-email" name="email" autocomplete="email" inputmode="email" maxlength="254" placeholder="you@example.com" spellcheck="false">
          <button type="submit" class="button">Send</button>
        </div>
        <p class="notify-hint">Stored with your marks, used for that one note, never shared.</p>
        <div class="turnstile-slot" data-turnstile-slot></div>
        <p class="probe-status" data-probe-status role="status" aria-live="polite"></p>
      </div>
    </form>
    </div>
  </div>
</section>

<section class="section section-last" id="support" aria-labelledby="support-title">
  <div class="wrap split">
    <div class="split-head">
      <p class="caps">Support</p>
      <h2 id="support-title">Built in the open, by one person.</h2>
    </div>
    <div class="split-body">
    <p class="section-lede">Velvet is free and stays free. If it earns a place in your living room, sponsoring helps keep the work going.</p>
    <p class="hero-actions support-actions">
      <a class="button button-primary" href="${model.sponsorsUrl}">Sponsor on GitHub</a>
      <a class="button" href="/cla">Contribute code</a>
    </p>
    <p class="support-links"><a href="${model.repoUrl}/blob/master/LICENSE">License</a> <span class="dot">·</span> <a href="${model.repoUrl}/blob/master/TRADEMARK.md">Trademark policy</a> <span class="dot">·</span> <a href="/cla">Contributor agreement</a></p>
    </div>
  </div>
</section>`;

  return layout({
    title: "Velvet · Private living-room cinema",
    description:
      "Velvet is a self-hosted streaming engine for Android TV and Fire TV. An always-on brain picks the stream your TV plays natively. Zero transcode, pure signal.",
    path: "/",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-home",
    turnstile: model.turnstileSiteKey !== null,
    nav,
    main,
  });
}
