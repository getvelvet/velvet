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
  {
    key: "media_adapters",
    title: "Jellyfin / Plex / WebDAV adapters",
    line: "Play from a Jellyfin, Plex, or WebDAV server you already run. Local folders already work.",
  },
  { key: "cloud_relay", title: "Velvet Cloud Relay", line: "An optional hosted relay for reaching your brain away from home." },
];

const SHIPPED_V1: { label: string; detail: string }[] = [
  { label: "Phone Watch Here & Night mix", detail: "Same print in Safari or Chrome at /remote, with a switchable dialogue mix." },
  { label: "Embedded MKV subtitles", detail: "Read directly from the file’s Cues index — zero ffmpeg demux, Signs & Songs auto-picked." },
  { label: "LG webOS preview (Path A2)", detail: "Shared Zig core compiled to Wasm32 driving a 60 fps retained DOM shell + Starfish direct play." },
  { label: "Local library folders", detail: "MKV and MP4 drives on Linux, macOS, and Windows beside debrid sources, with local sidecars." },
  { label: "Native anime & opt-in wrestling", detail: "AniList franchise spine and SeaDex ranking; spoiler-free wrestling when enabled." },
  { label: "Projection Glass captions", detail: "Minimal, Glass, Cinema, and High Contrast caption styles rendered at living-room scale." },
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
      <li class="nav-wide"><a href="#the-print">The print</a></li>
      <li><a href="#install">Install</a></li>
      <li class="nav-wide"><a href="#gallery">Gallery</a></li>
      <li class="nav-wide"><a href="#roadmap">Roadmap</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
    </ul>`;

  const main = html`<section class="hero" aria-labelledby="hero-title">
  <div class="hero-drape" aria-hidden="true"></div>
  <div class="wrap hero-inner">
    <p class="caps hero-eyebrow">Self-hosted <span class="dot">·</span> Open source<span class="eyebrow-wide"> <span class="dot">·</span> V1 Preview</span></p>
    <h1 id="hero-title">Private living-room cinema. <span class="hero-line">Zero transcode, pure signal.</span></h1>
    <p class="hero-lede">Velvet is a streaming engine you host yourself. An always-on brain finds the print each screen can play natively and hands it straight to the hardware decoder. The picture is never re-encoded.</p>
    <p class="hero-actions">
      <a class="button button-primary" href="#install">Install</a>
      <a class="button" href="${model.repoUrl}">View on GitHub</a>
    </p>
    <p class="caps hero-screens"><span class="nowrap">Android TV</span> <span class="dot">·</span> <span class="nowrap">Google TV</span> <span class="dot">·</span> <span class="nowrap">Fire TV</span> <span class="dot">·</span> <span class="nowrap">LG webOS preview</span> <span class="dot">·</span> <span class="nowrap">Phone &amp; laptop</span></p>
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
    <div class="signal-figure" role="figure" aria-label="Velvet signal paths for TVs and phones">
      <div class="signal-lane">
        <p class="caps signal-lane-label">Living-room TV path</p>
        <div class="signal-nodes">
          <div class="signal-node">
            <strong>Debrid or local drive</strong>
            <span>Original MKV / MP4</span>
          </div>
          <span class="signal-arrow" aria-hidden="true">→</span>
          <div class="signal-node signal-node-accent">
            <strong>TV hardware decoder</strong>
            <span>Direct play · 4K HDR untouched</span>
          </div>
        </div>
        <p class="signal-note">The brain probes headers and ranks prints, then steps out of the video path. Android TV, Fire TV, and LG webOS pull video straight into hardware.</p>
      </div>
      <div class="signal-lane">
        <p class="caps signal-lane-label">Phone &amp; browser path</p>
        <div class="signal-nodes">
          <div class="signal-node">
            <strong>Same print</strong>
            <span>Video copied (<code>-c:v copy</code>)</span>
          </div>
          <span class="signal-arrow" aria-hidden="true">→</span>
          <div class="signal-node">
            <strong>Browser at <code>/remote</code></strong>
            <span>Remuxed container + Night mix + MKV subs</span>
          </div>
        </div>
        <p class="signal-note">When you catch a film on your phone or laptop, the brain remuxes the container without re-encoding a single video frame and streams embedded MKV subtitles on demand.</p>
      </div>
    </div>
    <div class="facts facts-three">
      <div class="fact">
        <p class="caps fact-label">Brain</p>
        <h3>Always-on Rust Brain</h3>
        <p>A headless service on Linux, macOS, or Windows (systemd, launchd, or Task Scheduler). It keeps catalogs warm, byte-probes candidate prints for every TV’s real codec and audio path, and syncs watch state across the house.</p>
      </div>
      <div class="fact">
        <p class="caps fact-label">Screens</p>
        <h3>One Zig Core, Thin Clients</h3>
        <p>Native Zig/GLES on Android TV, Google TV, and Fire TV; the same Zig state core compiled to Wasm32 driving a 60 fps DOM shell on LG webOS preview; and zero-install Watch Here in any browser.</p>
      </div>
      <div class="fact">
        <p class="caps fact-label">Plugins &amp; License</p>
        <h3>Open Source, Sandboxed</h3>
        <p>AGPLv3 for the brain and clients. Every provider plugin runs inside a Wasmtime sandbox on an MIT-licensed WIT ABI, so anyone can write and share adapters without touching the core.</p>
      </div>
    </div>
  </div>
</section>

<section class="section" id="the-print" aria-labelledby="print-title">
  <div class="wrap proof-split">
    <figure class="screen proof-screen">
      <img src="/assets/screens/source-picker.webp" width="1920" height="1080" loading="lazy" alt="Choose Source dialog on Velvet TV showing 4K WEB-DL DV HEVC AC3 5.1 highlighted as Optical native, 4K Remux TrueHD 7.1 labeled Heavy for optical, and 1080p AAC labeled Audio unverified.">
      <figcaption class="caps">Choose Source <span class="dot">·</span> Hardware-truth ranking in 312 ms</figcaption>
    </figure>
    <div class="proof-copy">
      <p class="caps">The print</p>
      <h2 id="print-title">It ranks for the TV you actually own.</h2>
      <p class="section-lede">Release names lie and soundbars have real limits. The brain byte-probes each candidate against that TV’s real audio link and decoder before you press play.</p>
      <dl class="truth-list">
        <div class="truth-row">
          <dt>Optical native</dt>
          <dd>AC-3 or DTS 5.1 that passes cleanly over TOSLINK optical without dropping surround channels.</dd>
        </div>
        <div class="truth-row">
          <dt>Heavy for optical</dt>
          <dd>Lossless TrueHD 7.1 flagged honestly on optical sets instead of silently breaking audio.</dd>
        </div>
        <div class="truth-row">
          <dt>Audio unverified</dt>
          <dd>Never guesses when a file header could not be confirmed; you see what the brain verified.</dd>
        </div>
      </dl>
    </div>
  </div>
</section>

<section class="section" id="phone" aria-labelledby="phone-title">
  <div class="wrap phone-split">
    <div class="phone-copy">
      <p class="caps">Phone &amp; browser</p>
      <h2 id="phone-title">No TV required.</h2>
      <p class="section-lede">Your brain serves a companion remote and full bedside player at <code>/remote</code>. Start a film right in your hand, or catch what is playing in the living room at the exact same second.</p>
      <dl class="phone-facts">
        <div>
          <dt>Same print</dt>
          <dd>Video frames are copied untouched into a browser-friendly container; no GPU transcode farm needed.</dd>
        </div>
        <div>
          <dt>Night mix</dt>
          <dd>A dialogue-forward stereo mix you can flip on mid-film when the house is asleep.</dd>
        </div>
        <div>
          <dt>Subtitles from the MKV itself</dt>
          <dd>Windowed <code>Cues</code> extraction reads embedded ASS and SRT tracks straight out of multi-gigabyte MKVs without demuxing the whole file.</dd>
        </div>
        <div>
          <dt>Sized for the link</dt>
          <dd>Caps mobile bitrate automatically — around 15 Mbps at home on Wi-Fi and 10 Mbps away over Tailscale.</dd>
        </div>
      </dl>
    </div>
    <figure class="screen phone-screen">
      <img src="/assets/screens/web-remote-compact.webp" width="780" height="1688" loading="lazy" alt="Velvet Phone Remote and Watch Here companion served by the brain at /remote.">
      <figcaption><span class="caps">Served at <code>/remote</code></span> Nothing to install. Works in Safari and Chrome on your own network.</figcaption>
    </figure>
  </div>
</section>

<section class="section" id="programme" aria-labelledby="programme-title">
  <div class="wrap">
    <p class="caps">Programme</p>
    <h2 id="programme-title">Built for how people actually watch.</h2>
    <ul class="programme-list">
      <li class="programme-row">
        <h3>Your own drives</h3>
        <p>Point your Linux, macOS, or Windows brain at local MKV and MP4 folders and play them right beside debrid sources, complete with local sidecar subtitles and shared watch progress.</p>
      </li>
      <li class="programme-row">
        <h3>Anime, natively</h3>
        <p>AniList franchise spines and seasons work out of the box with zero API keys, paired with SeaDex release ranking and automatic English / Signs &amp; Songs subtitle selection.</p>
      </li>
      <li class="programme-row">
        <h3>Wrestling, if you ask</h3>
        <p>Off by default so it never clutters TV Shows. Turn it on once for newest-first event ordering, neutral titles, no spoiler stills, and suppressed Up Next.</p>
      </li>
    </ul>
  </div>
</section>

<section class="section" id="install" aria-labelledby="install-title">
  <div class="wrap">
    <p class="caps">Install</p>
    <h2 id="install-title">A brain, then a screen.</h2>
    <p class="section-lede">Start the brain on an always-on machine, then open Velvet on your TV or phone. Screens find the brain automatically on the same network.</p>

    <div class="tabs" data-tabs>
      <div class="tablist" role="tablist" aria-label="Install method">
        <button type="button" role="tab" id="tab-agent" aria-controls="install-agent" aria-selected="true">Agent Skill</button>
        <button type="button" role="tab" id="tab-docker" aria-controls="install-docker" aria-selected="false" tabindex="-1">Docker</button>
        <button type="button" role="tab" id="tab-binary" aria-controls="install-binary" aria-selected="false" tabindex="-1">Binary</button>
        <button type="button" role="tab" id="tab-tv" aria-controls="install-tv" aria-selected="false" tabindex="-1">Screens</button>
      </div>

      <div class="panel" role="tabpanel" id="install-agent" aria-labelledby="tab-agent" tabindex="0">
        <h3 class="panel-title">Agent Skill</h3>
        <p>Hand the whole setup to your coding agent. The skill installs the brain, connects your providers, and pairs a TV, and it never sees your API keys.</p>
        ${command("cmd-agent", "Add the Velvet setup skill", `npx skills add ${model.repoSlug} --skill velvet-setup`)}
        <p class="panel-note">Then ask it to set up Velvet on this machine. <a href="${skillUrl}">Read the playbook it follows</a>. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-docker" aria-labelledby="tab-docker" tabindex="0">
        <h3 class="panel-title">Docker</h3>
        <p>For Linux with Docker running — host networking lets every TV find the brain over mDNS. On macOS or Windows, the native Binary tab avoids Docker Desktop’s bridge networking.</p>
        ${command(
          "cmd-docker",
          "Start the brain with Docker Compose",
          `git clone --depth 1 ${cloneUrl} ~/velvet\ncd ~/velvet && mkdir -p config data\nVELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d`,
        )}
        <p class="panel-note">Then add your provider keys on the page this prints:</p>
        ${command("cmd-docker-setup", "Print the setup link", "docker compose exec velvet velvet setup-url")}
        <p class="panel-note"><a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-binary" aria-labelledby="tab-binary" tabindex="0">
        <h3 class="panel-title">Binary</h3>
        <p>Native builds for Linux (x86_64 and arm64), macOS (Apple silicon and Intel), and Windows 10/11 (x64) — with background service install via systemd, launchd, or Task Scheduler.</p>
        <p class="caps binary-label">Linux &amp; macOS</p>
        ${command("cmd-binary", "Install the prebuilt brain on Linux or macOS", `curl -fsSL ${model.origin}/install.sh | bash`)}
        <p class="caps binary-label">Windows 10 / 11 (PowerShell)</p>
        ${command("cmd-binary-win", "Install the prebuilt brain on Windows", `irm ${model.origin}/install.ps1 | iex`)}
        <p class="panel-note">Both scripts download the release and <code>SHA256SUMS.txt</code> from GitHub and refuse to unpack unless the SHA-256 checksum matches. Read <a href="/install.sh">install.sh</a> or <a href="/install.ps1">install.ps1</a> first. <a class="nowrap" href="#install-tv" data-tab-target="install-tv">Next: add a screen →</a></p>
      </div>

      <div class="panel" role="tabpanel" id="install-tv" aria-labelledby="tab-tv" tabindex="0">
        <h3 class="panel-title">Screens</h3>

        <details class="screen-disclosure" name="screen" open>
          <summary>Fire TV, Google TV &amp; Android TV</summary>
          <div class="screen-disclosure-body">
            <p>For Fire TV, Google TV, and Android TV on Android 9 or newer. The address below always serves the newest signed APK.</p>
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
            <p>Runs the same Zig TV state core compiled to Wasm32 over a 60 fps retained DOM shell, with Starfish 4K HDR direct play and windowed MKV subtitles. Sideloads over Developer Mode or rooted SSH with zero LG SDK required:</p>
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
            <p>Nothing to install. Open <code>http://&lt;your-brain&gt;:7420/remote</code> in Safari or Chrome on your home Wi-Fi or Tailscale network for the remote, Browse wall, and Watch Here player.</p>
          </div>
        </details>
      </div>
    </div>
  </div>
</section>

<section class="section" id="gallery" aria-labelledby="gallery-title">
  <div class="wrap">
    <p class="caps">From the projection room</p>
    <h2 id="gallery-title">The films bring the color.</h2>
    <p class="section-lede">Every picture here is a capture of the software running. Nothing is mocked up.</p>
    <div class="gallery-plates">
      <figure class="screen">
        <img src="/assets/screens/detail-trailer.webp" width="1920" height="1080" loading="lazy" alt="Detail view for a film: title, year and end time, a synopsis, Resume and Choose Source buttons, and the official trailer playing muted at the right.">
        <figcaption><span class="caps">Detail <span class="dot">·</span> Inline trailer</span> One title, one line of metadata, and the time it ends. The trailer plays muted beside it until you ask for sound.</figcaption>
      </figure>
      <figure class="screen">
        <img src="/assets/screens/playback-osd.webp" width="1920" height="1080" loading="lazy" alt="Playback controls over a sunset scene: title and episode at the top with the line 4K, Dolby Vision, HEVC, EAC-3 5.1, a slim progress bar and five buttons at the bottom.">
        <figcaption><span class="caps">Playback <span class="dot">·</span> Transparent OSD</span> Controls keep to the edges and the middle of the picture stays clear. The spec line reports the stream as it is.</figcaption>
      </figure>
      <figure class="screen">
        <img src="/assets/screens/settings-subtitles.webp" width="1920" height="1080" loading="lazy" alt="Velvet Subtitles settings inspector showing Minimal, Glass, Cinema, and High Contrast caption styles with a live specimen preview.">
        <figcaption><span class="caps">Subtitles <span class="dot">·</span> Projection Glass</span> Four living-room caption treatments with live preview and speaker/SFX semantics.</figcaption>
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
      <div class="shipped-ledger">
        <p class="caps shipped-heading">Shipped in V1 Preview</p>
        <ul class="shipped-list">
          ${SHIPPED_V1.map((item) => html`<li><strong>${item.label}</strong> — ${item.detail}</li>`)}
        </ul>
      </div>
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
    <p class="section-lede">Velvet is free and stays free — AGPLv3 for the brain and clients, MIT for the plugin WIT ABI. If it earns a place in your living room, sponsoring helps keep the work going.</p>
    <p class="hero-actions support-actions">
      <a class="button button-primary" href="${model.sponsorsUrl}">Sponsor on GitHub</a>
      <a class="button" href="/cla">Contribute code</a>
    </p>
    <p class="support-links"><a href="${model.repoUrl}/blob/master/LICENSE">License</a> <span class="dot">·</span> <a href="${model.repoUrl}/blob/master/docs/legal/TRADEMARK.md">Trademark policy</a> <span class="dot">·</span> <a href="/cla">Contributor agreement</a></p>
    </div>
  </div>
</section>`;

  return layout({
    title: "Velvet · Private living-room cinema",
    description:
      "Velvet is a self-hosted streaming engine for Android TV, Fire TV, LG webOS preview, and phone Watch Here. An always-on brain picks the print each screen plays natively.",
    path: "/",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-home",
    turnstile: model.turnstileSiteKey !== null,
    nav,
    main,
  });
}
