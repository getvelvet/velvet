import { escapeHtml, html, trusted, type Markup } from "./html.ts";
import { layout } from "./layout.ts";
import { guideLinks } from "./guides.ts";
import {
  CHAPTERS,
  PICK_ALTERNATES,
  PICK_BY_NAME,
  PICK_CHECKED,
  PICK_FILENAME,
  ROOM_SUMMARY,
  SWITCH_FROM,
  WALL_FILMS,
  WALL_SOURCES,
} from "../showcase-data.ts";

export interface HomeModel {
  origin: string;
  repoUrl: string;
  repoSlug: string;
  sponsorsUrl: string;
  /** Validated Downloader code (digits only), or null while it has not been minted. */
  downloaderCode: string | null;
}

/** Bump when any capture under /assets/screens changes, so browsers drop the cached copy. */
const SCREENS_VERSION = "11";
const MEDIA_VERSION = "1";

function shot(name: string): string {
  return `/assets/screens/${name}.webp?v=${SCREENS_VERSION}`;
}

function media(name: string): string {
  return `/assets/media/${name}?v=${MEDIA_VERSION}`;
}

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
  const lines = text.split("\n").map((line) => html`<span class="cmd-line">${wrappable(line)}</span>`);
  return html`<div class="cmd">
      <pre id="${id}" tabindex="0" aria-label="${label}" data-copy-text="${text}"><code>${lines}</code></pre>
      <button type="button" class="copy" data-copy="${id}" aria-label="Copy: ${label}"><span class="copy-label is-idle">Copy</span><span class="copy-label is-done" aria-hidden="true">Copied</span></button>
    </div>`;
}

/** A two-state switch drawn on the TV frame. Each chapter has exactly one, in the same corner. */
function frameToggle(label: string, attr: string, options: { value: string; text: string; on: boolean }[]): Markup {
  return html`<div class="frame-toggle" role="group" aria-label="${label}">${options.map(
    (option) => html`<button type="button" class="frame-opt" ${trusted(attr)}="${option.value}" aria-pressed="${option.on ? "true" : "false"}">${option.text}</button>`,
  )}</div>`;
}

const SCRUB = html`<div class="osd-scrub">
              <span class="tabular">1:10:22</span>
              <span class="osd-track"><span class="osd-fill"></span><span class="osd-thumb"></span></span>
              <span class="tabular">2:46:00</span>
            </div>`;

export function renderHome(model: HomeModel): string {
  const host = new URL(model.origin).host;
  const skillUrl = `${model.repoUrl}/blob/master/skills/velvet-setup/SKILL.md`;
  const profileSkillUrl = `${model.repoUrl}/blob/master/skills/velvet-profile/SKILL.md`;
  const cloneUrl = `${model.repoUrl}.git`;

  const nav = html`<ul class="nav-links">
      <li class="nav-wide"><a href="#switch">Why switch</a></li>
      <li><a href="/for">Setups</a></li>
      <li class="nav-away"><a href="/away">Away</a></li>
      <li class="nav-wide"><a href="${model.repoUrl}">GitHub</a></li>
      <li><a class="button button-primary nav-cta" href="#install">Install Velvet</a></li>
    </ul>`;

  const lead = WALL_FILMS[0]!;
  const rawFilename = PICK_FILENAME.map((token) => token.text).join("");

  const main = html`
<!-- Band 1: the hero is the tour. One TV, one phone, four chapters. -->
<section class="band band-hero" aria-labelledby="hero-title">
  <div class="wrap hero-wrap">
    <div class="hero-copy">
      <p class="micro-caps hero-kicker">V1 Preview <span class="dot" aria-hidden="true">·</span> Free &amp; open source</p>
      <h1 id="hero-title">Pick a movie. <span class="hero-line">Press OK.</span></h1>
      <p class="hero-lede">Velvet runs on a computer you already own. It gathers everything you watch onto one wall, starts the copy that fits your TV and soundbar, and keeps your place from the couch to bed.</p>
      <p class="hero-actions">
        <a class="button button-primary button-hero" href="#install">Install Velvet</a>
        <a class="button button-hero" href="${model.repoUrl}">View on GitHub</a>
      </p>
      <p class="hero-proof-note">No account, no subscription. Nothing to buy.</p>
    </div>

    <div class="stage" id="tour-stage" data-stage data-chapter="wall" data-wall="wall" data-pick="clean" data-room="optical" data-osd="on" data-handoff="tv" role="group" aria-label="Velvet on a living-room TV, with the phone remote beside it">
      <div class="tv-bezel">
        <div class="tv-surface">
          <div class="tv-backdrops" aria-hidden="true">
            ${WALL_FILMS.map(
              (film, index) => html`<img class="tv-backdrop-img${index === 0 ? " is-active" : ""}" data-backdrop="${index}" src="${media(`backdrops/${film.id}.webp`)}" width="${index === 0 ? "1280" : "960"}" height="${index === 0 ? "720" : "540"}" alt=""${index === 0 ? ' fetchpriority="high"' : ' loading="lazy" decoding="async"'}>`,
            )}
          </div>
          <div class="tv-scrim" aria-hidden="true"></div>

          <div class="scene scene-wall" data-scene="wall">
            <div class="tv-topbar">
              <span class="tv-brand-tag"><span class="tv-swatch-mini" aria-hidden="true"></span>velvet <span class="tv-sep" aria-hidden="true">|</span> <span class="tv-section">Movies</span></span>
              ${frameToggle("Before and after Velvet", "data-set-wall", [
                { value: "apps", text: "Five apps", on: false },
                { value: "wall", text: "One wall", on: true },
              ])}
            </div>
            <ul class="wall-sources" aria-label="Where Velvet found it">
                ${WALL_SOURCES.map(
                  (source) => html`<li class="src" data-src="${source.id}"><span class="src-name">${source.name}</span><span class="src-body" aria-hidden="true"><span class="src-entry">${source.entry}</span><span class="src-bar"></span><span class="src-bar"></span></span></li>`,
                )}
              </ul>
            <div class="wall-meta">
              <p class="tv-film-title" data-film-title>${lead.title}</p>
              <p class="tv-film-line"><span data-film-facts>${lead.year} · ${lead.cert} · ${lead.runtime}</span> <span class="dot" aria-hidden="true">·</span> <span class="tv-ends tabular">Ends at <span data-film-ends>${lead.endsAt}</span></span></p>
              <p class="wall-merged"><span class="tabular" data-film-copies>${lead.copies}</span> copies, one entry</p>
            </div>
            <p class="wall-apps-note" aria-hidden="true">One film. Five places. Five spellings.</p>
            <div class="tv-poster-wall" role="group" aria-label="Tonight’s wall">
              ${WALL_FILMS.map(
                (film, index) => html`<button type="button" class="tv-poster${index === 0 ? " is-focused" : ""}" aria-label="${film.title} (${film.year})" aria-current="${index === 0 ? "true" : "false"}" data-poster="${index}" data-title="${film.title}" data-facts="${film.year} · ${film.cert} · ${film.runtime}" data-ends="${film.endsAt}" data-copies="${film.copies}">
                  <img class="tv-poster-img" src="${media(`posters/${film.id}.webp`)}" width="260" height="390" alt=""${index === 0 ? ' fetchpriority="high"' : ' decoding="async"'}>
                </button>`,
              )}
            </div>
          </div>

          <div class="scene scene-pick" data-scene="pick">
            <div class="tv-topbar">
              <span class="scene-kicker"><span class="micro-caps">Choose Source</span><span class="scene-sub" data-room-summary data-optical="${ROOM_SUMMARY.optical}" data-earc="${ROOM_SUMMARY.earc}">${ROOM_SUMMARY.optical}</span></span>
              ${frameToggle("The room’s sound", "data-set-room", [
                { value: "optical", text: "Optical soundbar", on: true },
                { value: "earc", text: "HDMI eARC", on: false },
              ])}
            </div>
            <div class="pick-card">
              <div class="pick-head">
                <p class="pick-label micro-caps"><span class="pick-label-raw">The filename says</span><span class="pick-label-clean">Velvet checked inside</span></p>
                <p class="pick-verdict"><span class="verdict verdict-raw" data-tone="${PICK_BY_NAME.optical.tone}" data-pick-byname data-optical="${PICK_BY_NAME.optical.label}" data-optical-tone="${PICK_BY_NAME.optical.tone}" data-earc="${PICK_BY_NAME.earc.label}" data-earc-tone="${PICK_BY_NAME.earc.tone}">${PICK_BY_NAME.optical.label}</span><span class="verdict verdict-clean" data-tone="${PICK_CHECKED.optical.tone}" data-pick-checked data-optical="${PICK_CHECKED.optical.label}" data-optical-tone="${PICK_CHECKED.optical.tone}" data-earc="${PICK_CHECKED.earc.label}" data-earc-tone="${PICK_CHECKED.earc.tone}">${PICK_CHECKED.optical.label}</span></p>
              </div>
              <p class="pick-file" aria-label="${rawFilename}">${PICK_FILENAME.map((token) => html`<span class="tok${token.keep ? " tok-keep" : " tok-cut"}" aria-hidden="true"><span>${token.text}</span></span>`)}<span class="tok-found" data-pick-found data-optical="${PICK_CHECKED.optical.found}" data-earc="${PICK_CHECKED.earc.found}">${PICK_CHECKED.optical.found}</span></p>
              <p class="pick-why" data-pick-why data-optical="${PICK_CHECKED.optical.why}" data-earc="${PICK_CHECKED.earc.why}">${PICK_CHECKED.optical.why}</p>
              <button type="button" class="pick-peek" data-pick-peek aria-pressed="false">Show the filename</button>
            </div>
            <ol class="pick-alts" start="2" aria-label="Other copies, ranked">
              ${PICK_ALTERNATES.map(
                (alt, index) => html`<li class="pick-alt"><span class="alt-rank tabular" aria-hidden="true">${index + 2}</span><span class="alt-specs">${alt.specs}</span><span class="alt-origin">${alt.origin}</span><span class="verdict" data-tone="${alt.verdict.optical.tone}" data-alt-verdict data-optical="${alt.verdict.optical.label}" data-optical-tone="${alt.verdict.optical.tone}" data-earc="${alt.verdict.earc.label}" data-earc-tone="${alt.verdict.earc.tone}">${alt.verdict.optical.label}</span></li>`,
              )}
            </ol>
          </div>

          <div class="scene scene-picture" data-scene="picture">
            <div class="tv-topbar">
              <div class="osd-top"><p class="osd-title">Dune: Part Two</p><p class="osd-spec">4K · HDR10 · DD 5.1 · Original file</p></div>
              ${frameToggle("Playback controls", "data-set-osd", [
                { value: "off", text: "Just the film", on: false },
                { value: "on", text: "Controls up", on: true },
              ])}
            </div>
            <div class="caption-band">
              <div class="caption-cue">
                <p class="caption-sfx">[wind over the dunes]</p>
                <p class="caption-dialogue">– Stay low until the ridge clears.</p>
              </div>
            </div>
            <div class="osd-bottom" aria-hidden="true">
              ${SCRUB}
              <div class="osd-pills"><span class="osd-pill is-focused">Pause</span><span class="osd-pill">Subtitles</span><span class="osd-pill">Audio</span><span class="osd-pill">Sources</span></div>
            </div>
          </div>

          <div class="scene scene-handoff" data-scene="handoff">
            <div class="tv-topbar">
              <span class="scene-kicker"><span class="micro-caps">Living room</span><span class="scene-sub" data-handoff-status data-tv="Playing · 1:10:22" data-phone="Paused · your phone has it">Playing · 1:10:22</span></span>
              ${frameToggle("Where the film plays", "data-set-handoff", [
                { value: "tv", text: "Living room", on: true },
                { value: "phone", text: "This phone", on: false },
              ])}
            </div>
            <div class="handoff-veil" aria-hidden="true">
              <p class="micro-caps">Picked up five seconds back</p>
              <p class="handoff-veil-title">Playing on your phone</p>
            </div>
            <div class="handoff-foot" aria-hidden="true">
              ${SCRUB}
            </div>
          </div>
        </div>
      </div>

      <div class="phone" data-companion>
        <img class="phone-img" src="${shot("remote-ochre")}" width="780" height="1688" loading="lazy" decoding="async" alt="Velvet’s phone remote in Warm Ochre: Dune: Part Two at 1:10:17 with a This phone button above the felt Velvet Pad.">
        <p class="phone-badge"><span class="phone-badge-dot" aria-hidden="true"></span>Watch Here <span class="dot" aria-hidden="true">·</span> Late-night audio</p>
      </div>
      <span class="handoff-chip tabular" aria-hidden="true"><span class="chip-tv">1:10:22</span><span class="chip-phone">−5s · 1:10:17</span></span>
    </div>

    <div class="chapters" data-chapters>
      <button type="button" class="tour-toggle" data-tour-toggle aria-label="Pause the tour" hidden>
        <svg class="tour-icon tour-icon-pause" viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" focusable="false"><path fill="currentColor" d="M4 2.5h2.6v11H4zM9.4 2.5H12v11H9.4z"/></svg>
        <svg class="tour-icon tour-icon-play" viewBox="0 0 16 16" width="14" height="14" aria-hidden="true" focusable="false"><path fill="currentColor" d="M5 2.4v11.2a.6.6 0 0 0 .92.5l8.6-5.6a.6.6 0 0 0 0-1L5.92 1.9A.6.6 0 0 0 5 2.4z"/></svg>
      </button>
      <ol class="chapter-list" data-chapter-list>
        ${CHAPTERS.map(
          (chapter, index) => html`<li class="chapter${index === 0 ? " is-active" : ""}" id="chapter-${chapter.id}" data-chapter-tab="${chapter.id}">
          <span class="chapter-track" aria-hidden="true"><span class="chapter-fill"></span></span>
          <span class="chapter-title"><span class="chapter-num tabular" aria-hidden="true">0${index + 1}</span><span class="chapter-name">${chapter.title}</span><span class="chapter-short">${chapter.short}</span></span>
          <span class="chapter-line">${chapter.line}</span>
        </li>`,
        )}
      </ol>
    </div>
  </div>
</section>

<!-- Band 2: why switch, by the setup you already run. -->
<section class="band band-switch" id="switch" aria-labelledby="switch-title">
  <div class="wrap">
    <div class="switch" data-switch>
      <div class="switch-head">
        <p class="micro-caps band-kicker">Works with what you already run</p>
        <h2 id="switch-title">Keep your setup. <span class="nowrap">Lose what bugs you.</span></h2>
        <div class="switch-from" role="radiogroup" aria-labelledby="switch-legend">
          <span class="micro-caps switch-legend" id="switch-legend">I watch with</span>
          ${SWITCH_FROM.map(
            (from, index) => html`<input class="switch-radio" type="radio" name="from" id="from-${from.slug}" value="${from.slug}"${index === 0 ? " checked" : ""}><label class="switch-chip" for="from-${from.slug}">${from.name}</label>`,
          )}
        </div>
      </div>
      <div class="switch-panels">
        ${SWITCH_FROM.map(
          (from) => html`<div class="switch-panel" data-from="${from.slug}">
          <ul class="relief-list">
            ${from.points.map((point) => html`<li class="relief-row"><span class="pain">${point.pain}</span><span class="relief-arrow" aria-hidden="true"></span><span class="relief">${point.relief}</span></li>`)}
          </ul>
          <p class="switch-foot"><span>${from.keep}</span> <a href="/for/${from.slug}">What carries over from ${from.linkName}<span aria-hidden="true"> →</span></a></p>
        </div>`,
        )}
      </div>
    </div>

    <p class="also-line"><span class="micro-caps">Also in the box</span> Household profiles <span class="dot" aria-hidden="true">·</span> Release Radar for films you’re waiting on <span class="dot" aria-hidden="true">·</span> Shelves that end before bedtime <span class="dot" aria-hidden="true">·</span> House Lights when you pause <span class="dot" aria-hidden="true">·</span> Four caption styles</p>

    <ul class="compat-strip" aria-label="Supported devices, platforms, and existing setups">
      <li><strong>TVs</strong> Android TV 9+ · Google TV · Fire TV · LG webOS <span class="micro-caps preview-tag">Preview</span></li>
      <li><strong>Phones &amp; laptops</strong> Safari or Chrome, nothing to install</li>
      <li><strong>Home computer</strong> Linux, macOS, and Windows</li>
      <li class="compat-links"><strong>Setup guides</strong> ${guideLinks()}</li>
      <li class="compat-away"><strong>Away from home</strong> <a href="/away">Reach your library over Tailscale<span aria-hidden="true"> →</span></a></li>
    </ul>
  </div>
</section>

<!-- Band 3: install in two steps. -->
<section class="band band-install" id="install" aria-labelledby="install-title">
  <div class="wrap install-wrap">
    <div class="install-head install-felt">
      <h2 id="install-title">Install Velvet</h2>
      <ol class="install-steps">
        <li><strong>Install it on a computer that stays on.</strong> A desktop, a mini PC, a home server.</li>
        <li><strong>Open it on a TV or phone.</strong> Screens on your Wi-Fi find it on their own.</li>
      </ol>
      <p class="install-felt-note">Android TV, Google TV, Fire TV, and LG webOS (preview). Or open Velvet in your browser.</p>
    </div>

        <div class="tabs install-box" data-tabs>
      <div class="tablist" role="tablist" aria-label="Install method">
        <button type="button" role="tab" id="tab-binary" aria-controls="install-binary" aria-selected="true">1 · Mac, Windows &amp; Linux</button>
        <button type="button" role="tab" id="tab-agent" aria-controls="install-agent" aria-selected="false" tabindex="-1">1 · With an AI agent</button>
        <button type="button" role="tab" id="tab-docker" aria-controls="install-docker" aria-selected="false" tabindex="-1">1 · Docker</button>
        <button type="button" role="tab" id="tab-tv" aria-controls="install-tv" aria-selected="false" tabindex="-1">2 · TVs &amp; phones</button>
      </div>

      <div class="panel" role="tabpanel" id="install-binary" aria-labelledby="tab-binary" tabindex="0">
        <h3 class="panel-title">Mac, Windows &amp; Linux</h3>
        <p>Prebuilt installers for Linux, macOS, and Windows 10/11. The script prints the one command that finishes setup.</p>
        <p class="micro-caps binary-label">Linux &amp; macOS</p>
        ${command("cmd-binary", "Install Velvet on Linux or macOS", `curl -fsSL ${model.origin}/install.sh | bash`)}
        <p class="micro-caps binary-label">Windows 10 / 11 (PowerShell)</p>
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
                <p class="micro-caps tv-label">With Downloader</p>
                <ol class="steps">
                  <li>Install <strong>Downloader</strong> by AFTVnews from the Appstore or Google Play.</li>
                  <li>Allow it to install unknown apps when the TV asks.</li>
                  <li>Enter the code, or type the address.</li>
                </ol>
                <dl class="tv-code">
                  <div>
                    <dt class="micro-caps">Downloader code</dt>
                    ${
                      model.downloaderCode
                        ? html`<dd class="code-digits" id="downloader-code">${groupCode(model.downloaderCode)}</dd>`
                        : html`<dd class="code-pending" id="downloader-code">Coming soon</dd>`
                    }
                  </div>
                  <div>
                    <dt class="micro-caps">Address</dt>
                    <dd class="tv-url"><span id="apk-url">${host}/apk</span> <button type="button" class="copy copy-inline" data-copy="apk-url" aria-label="Copy the APK address"><span class="copy-label is-idle">Copy</span><span class="copy-label is-done" aria-hidden="true">Copied</span></button></dd>
                  </div>
                </dl>
              </div>
              <div class="tv-col">
                <p class="micro-caps tv-label">Over ADB</p>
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
          <summary>LG webOS TVs <span class="micro-caps preview-tag">Preview</span></summary>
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
    title: "Velvet · Pick a movie. Press OK.",
    description:
      "Run Velvet once on a computer at home. It puts your libraries and sources on one wall, picks the copy that fits your TV and soundbar, and follows you to your phone.",
    path: "/",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-home",
    showcase: true,
    sponsorsUrl: model.sponsorsUrl,
    nav,
    main,
  });
}
