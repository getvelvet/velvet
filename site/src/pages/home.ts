import { escapeHtml, html, trusted, type Markup } from "./html.ts";
import { layout } from "./layout.ts";
import { guideLinks, guideList } from "./guides.ts";
import { DUNE_SOURCES, EVENING_FILMS, SWATCH_BOOK, type RankerCandidate } from "../showcase-data.ts";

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
const SMALL_WIDTH = 960;

function shot(name: string): string {
  return `/assets/screens/${name}.webp?v=${SCREENS_VERSION}`;
}

function shotSrcset(name: string, fullWidth: number): string {
  return `/assets/screens/${name}-${SMALL_WIDTH}.webp?v=${SCREENS_VERSION} ${SMALL_WIDTH}w, ${shot(name)} ${fullWidth}w`;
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

function renderSortRow(src: RankerCandidate, index: number): Markup {
  const isTop = index === 0;
  return html`<li class="sort-row${isTop ? " is-top" : ""}" data-sort-row data-id="${src.id}" data-rank-optical-verified="${src.opticalVerified.rank}" data-verdict-optical-verified="${src.opticalVerified.verdict}" data-tone-optical-verified="${src.opticalVerified.tone}" data-summary-optical-verified="${src.opticalVerified.summary}" data-rank-optical-raw="${src.opticalFilenameOnly.rank}" data-verdict-optical-raw="${src.opticalFilenameOnly.verdict}" data-tone-optical-raw="${src.opticalFilenameOnly.tone}" data-summary-optical-raw="${src.opticalFilenameOnly.summary}" data-rank-earc="${src.earc.rank}" data-verdict-earc="${src.earc.verdict}" data-tone-earc="${src.earc.tone}" data-summary-earc="${src.earc.summary}" data-rank-speakers="${src.speakers.rank}" data-verdict-speakers="${src.speakers.verdict}" data-tone-speakers="${src.speakers.tone}" data-summary-speakers="${src.speakers.summary}" data-chips-raw="${src.chips}" data-chips-verified="${src.verifiedChips}" data-has-verified="${src.hasVerifiedTrack ? "true" : "false"}">
    <div class="sort-raw" aria-hidden="true">${src.rawTokens.map((tok) => html`<span class="tok tok-${tok.role}">${tok.text}</span>`)}</div>
    <div class="sort-clean">
      <span class="sort-res">${src.resolution}</span>
      <div class="sort-main">
        <p class="sort-specs" data-sort-specs>${src.verifiedChips}</p>
        <p class="sort-file" data-sort-file>${src.rawFilename}</p>
        <p class="sort-why" data-sort-why>${src.opticalVerified.summary}</p>
      </div>
      <div class="sort-right">
        <span class="sort-origin">${src.origin}</span>
        <span class="sort-verdict" data-tone="${src.opticalVerified.tone}" data-sort-verdict>${src.opticalVerified.verdict}</span>
      </div>
    </div>
  </li>`;
}

export function renderHome(model: HomeModel): string {
  const host = new URL(model.origin).host;
  const skillUrl = `${model.repoUrl}/blob/master/skills/velvet-setup/SKILL.md`;
  const profileSkillUrl = `${model.repoUrl}/blob/master/skills/velvet-profile/SKILL.md`;
  const cloneUrl = `${model.repoUrl}.git`;

  const nav = html`<ul class="nav-links">
      <li class="nav-wide"><a href="#the-sort">How it chooses</a></li>
      <li><a href="/for">Setups</a></li>
      <li><a href="/away">Away</a></li>
      <li class="nav-wide"><a href="${model.repoUrl}">GitHub</a></li>
      <li><a class="button button-primary nav-cta" href="#install">Install Velvet</a></li>
    </ul>`;

  const leadFilm = EVENING_FILMS[0]!;
  const tvSizes = "(max-width: 640px) 92vw, (max-width: 1099px) 88vw, 960px";

  const main = html`
<!-- Beat 1: Opening — One film, one evening, interactive living-room wall -->
<section class="beat beat-hero" data-beat="hero" data-beat-dye="oxblood" aria-labelledby="hero-title">
  <div class="wrap hero-grid">
    <div class="hero-copy">
      <p class="micro-caps hero-kicker">V1 Preview <span class="dot" aria-hidden="true">·</span> Free &amp; open source</p>
      <h1 id="hero-title">Pick a movie. <span class="hero-line">Press OK.</span></h1>
      <p class="hero-lede">Velvet runs once on a computer you already own—gathering your libraries and streaming sources, picking the version that fits your TV and soundbar, and keeping your place on every screen.</p>
      <p class="hero-actions">
        <a class="button button-primary button-hero" href="#install">Install Velvet</a>
        <a class="button button-hero" href="#the-sort">See how it chooses</a>
      </p>
      <p class="hero-proof-note">Works with your local folders, Jellyfin, Plex, WebDAV, and compatible addons. No account, no subscription.</p>
    </div>

    <div class="hero-stage-shell" data-hero-wall>
      <div class="tv-bezel tv-bleed">
        <div class="tv-surface">
          <img class="tv-backdrop-img" src="${shot("browse")}" srcset="${shotSrcset("browse", 1920)}" sizes="${tvSizes}" width="1920" height="1080" alt="Velvet on a TV: the Movies wall with Trending selected, a six-poster row, and one details line with year, rating, runtime, and finish time." fetchpriority="high">
          <div class="tv-scrim" aria-hidden="true"></div>
          <div class="tv-chrome">
            <div class="tv-topbar">
              <span class="tv-brand-tag"><span class="tv-swatch-mini" aria-hidden="true"></span>velvet <span class="tv-sep" aria-hidden="true">|</span> Movies</span>
              <span class="tv-clock tabular" data-evening-clock>8:42 PM</span>
            </div>
            <div class="tv-hero-meta">
              <p class="tv-film-title" data-hero-film-title>${leadFilm.title}</p>
              <p class="tv-film-line">
                <span data-hero-film-year>${leadFilm.year}</span>
                <span class="dot" aria-hidden="true">·</span>
                <span data-hero-film-cert>${leadFilm.cert}</span>
                <span class="dot" aria-hidden="true">·</span>
                <span data-hero-film-runtime>${leadFilm.runtime}</span>
                <span class="dot" aria-hidden="true">·</span>
                <span class="tv-ends tabular">Ends at <span data-hero-film-ends>${leadFilm.endsAt}</span></span>
              </p>
              <p class="tv-film-synopsis" data-hero-film-synopsis>${leadFilm.synopsis}</p>
              <div class="tv-tabs-bar" aria-hidden="true">
                <span>Continue Watching</span>
                <span class="is-active">Trending</span>
                <span>Studios</span>
                <span>Genres</span>
                <span>Lists</span>
                <span>History</span>
              </div>
            </div>
            <div class="tv-poster-wall" role="listbox" aria-label="Interactive Velvet TV poster row">
              ${EVENING_FILMS.map(
                (film, index) => html`<button type="button" class="tv-poster ${film.hueClass}${index === 0 ? " is-focused" : ""}" role="option" aria-selected="${index === 0 ? "true" : "false"}" data-hero-poster data-index="${index}" data-title="${film.title}" data-year="${film.year}" data-cert="${film.cert}" data-runtime="${film.runtime}" data-ends="${film.endsAt}" data-synopsis="${film.synopsis}" data-dye="${film.dye}" data-sources="${film.sourceCount}">
                  <span class="tv-poster-art" aria-hidden="true">
                    <span class="tv-poster-eyebrow">${film.studio}</span>
                    <span class="tv-poster-name">${film.title}</span>
                    <span class="tv-poster-foot">${film.year} · ${film.sourceCount} copies</span>
                  </span>
                </button>`,
              )}
            </div>
            <div class="tv-hints">
              <span><strong>← / →</strong> Move focus</span>
              <span><strong>OK</strong> Rank copies <span class="dot" aria-hidden="true">·</span> <span data-hero-source-hint>${leadFilm.sourceCount} copies ready</span></span>
            </div>
          </div>
        </div>
      </div>
      <p class="stage-footnote">Move across the shelf with clicks or arrow keys. Your home computer handles indexing and artwork so the TV app opens fast and stays out of the way.</p>
    </div>
  </div>
</section>

<!-- Beat 2: Catalog Convergence — Dispersed silos collapse into one wall -->
<section class="beat beat-catalog" id="catalog" data-beat="catalog" data-beat-dye="oxblood" aria-labelledby="catalog-title">
  <div class="wrap">
    <div class="beat-head beat-head-split">
      <div>
        <p class="micro-caps beat-kicker">One wall, not five apps</p>
        <h2 id="catalog-title">Everything you watch. <span class="nowrap">One calm wall.</span></h2>
      </div>
      <p class="section-lede">Home media usually means juggling separate servers, duplicate addon rows, broken anime seasons, and re-configuring every TV stick. Velvet reads your sources once on one home computer and resolves them into a single living-room library.</p>
    </div>

    <div class="converge-stage" data-converge data-state="unified">
      <div class="converge-toolbar">
        <div class="segmented" role="group" aria-label="Catalog state">
          <button type="button" class="seg-btn" data-converge-btn="fragmented" aria-pressed="false">Before Velvet · 3 scattered worlds</button>
          <button type="button" class="seg-btn is-active" data-converge-btn="unified" aria-pressed="true">In Velvet · 1 unified wall</button>
        </div>
        <p class="converge-status tabular" data-converge-status>3 duplicate Dune entries merged · 6 unified shelves ready</p>
      </div>

      <div class="converge-grid">
        <article class="silo-card silo-collection" data-silo>
          <header class="silo-head">
            <span class="micro-caps">Your collection</span>
            <span class="silo-pill">Local · Jellyfin · Plex · WebDAV</span>
          </header>
          <ul class="silo-items">
            <li class="silo-item is-dup"><span>Dune.Part.Two.2024.REMUX.mkv</span><em>NAS /Movies</em></li>
            <li class="silo-item"><span>In the Mood for Love (2000)</span><em>Jellyfin</em></li>
            <li class="silo-item"><span>Chernobyl · S01</span><em>Plex</em></li>
          </ul>
        </article>

        <article class="silo-card silo-catalogs" data-silo>
          <header class="silo-head">
            <span class="micro-caps">Where you browse</span>
            <span class="silo-pill">TMDb · Trakt · AniList</span>
          </header>
          <ul class="silo-items">
            <li class="silo-item is-dup"><span>Dune: Part Two (2024)</span><em>TMDb Trending</em></li>
            <li class="silo-item"><span>Frieren · Cour 1–2 mapped</span><em>AniList native</em></li>
            <li class="silo-item"><span>Watch history &amp; lists</span><em>Trakt sync</em></li>
          </ul>
        </article>

        <article class="silo-card silo-streams" data-silo>
          <header class="silo-head">
            <span class="micro-caps">Where streams come from</span>
            <span class="silo-pill">Stremio addons · Provider plugins</span>
          </header>
          <ul class="silo-items">
            <li class="silo-item is-dup"><span>Dune.Part.Two · 4 cached links</span><em>Streaming addons</em></li>
            <li class="silo-item"><span>Comet · MediaFusion · Torrentio</span><em>Added once</em></li>
            <li class="silo-item"><span>Zero per-TV addon setup</span><em>Runs on your Brain</em></li>
          </ul>
        </article>
      </div>

      <div class="unified-wall-card" data-unified-wall>
        <div class="unified-wall-top">
          <div>
            <p class="micro-caps unified-kicker">Resolved by your home Brain</p>
            <h3 class="unified-title">Dune: Part Two <span class="unified-meta">2024 · PG-13 · 2h 46m · 5 copies merged from NAS, Jellyfin &amp; streaming addons</span></h3>
          </div>
          <span class="unified-badge">1 entry · 0 duplicates</span>
        </div>
        <div class="unified-shelves" aria-label="Six unified Velvet TV shelves">
          <span>Continue Watching</span>
          <span class="is-active">Trending</span>
          <span>Studios</span>
          <span>Genres</span>
          <span>Lists</span>
          <span>History</span>
        </div>
        <dl class="connection-strip" aria-label="Connection Wall links">
          <div><dt class="micro-caps">Directed by</dt><dd>Denis Villeneuve</dd></div>
          <div><dt class="micro-caps">Music by</dt><dd>Hans Zimmer</dd></div>
          <div><dt class="micro-caps">Studio</dt><dd>Legendary</dd></div>
          <div><dt class="micro-caps">Anime</dt><dd>Native AniList cours &amp; Signs/Songs</dd></div>
        </dl>
      </div>
    </div>

    <p class="compat-inline"><strong>Keep what you already run:</strong> ${guideLinks()}</p>
  </div>
</section>

<!-- Beat 3: The Sort — Interactive real ranker + "Filename lied" discovery + Dolly macro clip -->
<section class="beat beat-sort" id="the-sort" data-beat="sort" data-beat-dye="oxblood" aria-labelledby="sort-title">
  <div class="wrap">
    <div class="beat-head">
      <p class="micro-caps beat-kicker">Hardware-honest ranking</p>
      <h2 id="sort-title">Five copies of tonight’s film. <span class="hero-line">One fits your room.</span></h2>
      <p class="section-lede">Stop reading 90-character release filenames from the couch. Velvet scores every copy against each TV’s real picture and sound hardware—and checks inside the file itself to catch compatible audio tracks the filename left out.</p>
    </div>

    <div class="sort-stage" data-sort-stage data-view="ranked" data-room="optical" data-truth="verified">
      <div class="sort-controls">
        <div class="sort-control-group">
          <span class="micro-caps sort-control-label">Room audio &amp; display</span>
          <div class="segmented" role="radiogroup" aria-label="Choose room hardware">
            <button type="button" class="seg-btn is-active" role="radio" aria-checked="true" data-sort-room="optical">Living room · Optical</button>
            <button type="button" class="seg-btn" role="radio" aria-checked="false" data-sort-room="earc">Cinema · HDMI eARC</button>
            <button type="button" class="seg-btn" role="radio" aria-checked="false" data-sort-room="speakers">Bedroom · TV speakers</button>
          </div>
        </div>

        <div class="sort-control-group sort-control-toggles">
          <div class="segmented" role="group" aria-label="Source readout mode">
            <button type="button" class="seg-btn" data-sort-view="raw" aria-pressed="false">Raw filenames</button>
            <button type="button" class="seg-btn is-active" data-sort-view="ranked" aria-pressed="true">Velvet Choose Source</button>
          </div>
          <label class="truth-toggle">
            <input type="checkbox" data-sort-truth checked>
            <span>File header check <small>(catches hidden DD 5.1 track)</small></span>
          </label>
        </div>
      </div>

      <div class="sort-dialog">
        <div class="sort-dialog-head">
          <div>
            <p class="sort-dialog-title">Choose Source</p>
            <p class="sort-dialog-sub">Dune: Part Two <span class="dot" aria-hidden="true">·</span> <span data-sort-room-summary>Living room (Optical S/PDIF · DV Profile 8 / HDR10)</span></p>
          </div>
          <p class="sort-counter tabular" data-sort-counter>5 sources · 284 ms</p>
        </div>

        <div class="sort-callout" data-sort-callout>
          <span class="sort-callout-tag">Filename vs. truth</span>
          <p data-sort-callout-text>The top copy’s filename only mentions <code>TrueHD 7.1</code>, which looks heavy for optical—until Velvet checks inside the file and finds a clean embedded <code>DD 5.1</code> track. Uncheck “File header check” above to watch it drop.</p>
        </div>

        <ol class="sort-list" data-sort-list>
          ${DUNE_SOURCES.map((src, idx) => renderSortRow(src, idx))}
        </ol>

        <div class="sort-dialog-foot">
          <p class="sort-foot-note">Manual choice always stays one click away. Velvet marks what’s <strong>Optical native</strong>, <strong>Heavy for optical</strong>, or <strong>Audio unverified</strong> cleanly.</p>
          <a class="button button-primary" href="#living-room" data-sort-play>Play top pick · 4K</a>
        </div>
      </div>

      <div class="dolly-pair">
        <figure class="dolly-card" data-dolly-card>
          <div class="dolly-frame">
            <video class="dolly-video" data-dolly-video playsinline muted preload="none" poster="${media("dolly-source-rack-poster.jpg")}" width="1280" height="720" aria-label="Macro 3D focus rack across Velvet's Choose Source modal, shifting from 4K codec specs to the Optical native verdict.">
              <source src="${media("dolly-source-rack.mp4")}" type="video/mp4">
            </video>
            <button type="button" class="dolly-replay" data-dolly-replay hidden>Replay macro</button>
          </div>
          <figcaption class="dolly-caption"><strong>Real Choose Source UI, up close.</strong> Specs on the left, hardware verdict on the right—no guessing from ten feet.</figcaption>
        </figure>

        <figure class="capture-card">
          <img src="${shot("source-picker")}" srcset="${shotSrcset("source-picker", 1536)}" sizes="(max-width: 860px) 92vw, 540px" width="1536" height="864" loading="lazy" decoding="async" alt="Choose Source dialog on Velvet TV listing five versions of a film with Optical native, Optical downmix, Heavy for optical, and Audio unverified labels.">
          <figcaption class="dolly-caption"><strong>Direct capture from Velvet TV.</strong> Start point, finish time, and every alternate copy in one calm sheet.</figcaption>
        </figure>
      </div>
    </div>
  </div>
</section>

<!-- Beat 4: Living-Room Craft — Full-bleed playback, Projection Glass lift, House Lights -->
<section class="beat beat-living-room" id="living-room" data-beat="living-room" data-beat-dye="ochre" aria-labelledby="living-room-title">
  <div class="wrap">
    <div class="beat-head beat-head-split">
      <div>
        <p class="micro-caps beat-kicker">Built for a dark room</p>
        <h2 id="living-room-title">It starts. <span class="nowrap">The picture stays clear.</span></h2>
      </div>
      <p class="section-lede">Video plays straight on your TV at full original quality—no re-encoding, no waiting on a server to shrink it. Controls hug the outer edges, Projection Glass subtitles lift clear whenever controls appear, and House Lights dims the screen quietly if you pause for 25 seconds.</p>
    </div>

    <div class="cinema-stage" data-cinema-stage data-sub-style="glass" data-osd="off" data-house="off">
      <div class="cinema-frame">
        <img class="cinema-img" src="${shot("playback-osd")}" srcset="${shotSrcset("playback-osd", 1920)}" sizes="(max-width: 640px) 96vw, 1180px" width="1920" height="1080" loading="lazy" decoding="async" alt="Velvet playback screen over a warm desert horizon with controls pinned to the edges and the middle of the picture untouched.">
        <div class="cinema-scrim-top" aria-hidden="true"></div>
        <div class="cinema-scrim-bottom" aria-hidden="true"></div>

        <div class="cinema-osd-top" aria-hidden="true">
          <div>
            <p class="cinema-osd-title">Dune: Part Two</p>
            <p class="cinema-osd-spec">4K · HDR10 · HEVC · DD 5.1 · Optical native</p>
          </div>
          <div class="cinema-osd-clock tabular">
            <span>9:52 PM</span>
            <span class="cinema-osd-ends">Ends at 11:28 PM</span>
          </div>
        </div>

        <div class="caption-safe-band">
          <div class="caption-cue" data-caption-cue>
            <p class="caption-sfx">[distant desert wind]</p>
            <p class="caption-dialogue"><span class="caption-speaker">CHANI:</span> Stay low until the ridge clears.</p>
          </div>
        </div>

        <div class="cinema-osd-bottom" aria-hidden="true">
          <div class="cinema-scrub">
            <span class="tabular">1:10:22</span>
            <span class="cinema-scrub-track"><span class="cinema-scrub-fill"></span></span>
            <span class="tabular">2:46:00</span>
          </div>
          <div class="cinema-osd-buttons">
            <span class="osd-pill is-focused">Pause</span>
            <span class="osd-pill">Subtitles · English</span>
            <span class="osd-pill">Audio · DD 5.1</span>
            <span class="osd-pill">Sources</span>
            <span class="osd-pill">Stop</span>
          </div>
        </div>

        <div class="house-lights-veil" aria-hidden="true">
          <p class="micro-caps house-kicker">Paused · House Lights</p>
          <p class="house-title">Dune: Part Two</p>
          <p class="house-meta tabular">1:10:22 of 2:46:00 · Press any key to wake</p>
        </div>
      </div>

      <div class="cinema-controls">
        <div class="cinema-control-row">
          <span class="micro-caps">Projection Glass style</span>
          <div class="segmented" role="radiogroup" aria-label="Subtitle appearance">
            <button type="button" class="seg-btn" role="radio" aria-checked="false" data-sub-btn="minimal">Minimal</button>
            <button type="button" class="seg-btn is-active" role="radio" aria-checked="true" data-sub-btn="glass">Glass</button>
            <button type="button" class="seg-btn" role="radio" aria-checked="false" data-sub-btn="cinema">Cinema</button>
            <button type="button" class="seg-btn" role="radio" aria-checked="false" data-sub-btn="hc">High Contrast</button>
          </div>
        </div>
        <div class="cinema-control-row">
          <span class="micro-caps">Live playback states</span>
          <div class="cinema-action-pills">
            <button type="button" class="pill-toggle" data-osd-toggle aria-pressed="false">Show controls · lift subtitles</button>
            <button type="button" class="pill-toggle" data-house-toggle aria-pressed="false">Simulate 25s pause · House Lights</button>
          </div>
        </div>
      </div>

      <div class="living-proof-grid">
        <figure class="capture-card">
          <img src="${shot("detail-trailer")}" srcset="${shotSrcset("detail-trailer", 1920)}" sizes="(max-width: 860px) 92vw, 560px" width="1920" height="1080" loading="lazy" decoding="async" alt="Title detail view with year, rating, runtime, finish time, action buttons, and official trailer playing on the right.">
          <figcaption class="dolly-caption"><strong>Inline trailers &amp; clean detail pages.</strong> Year, runtime, finish time, and actions stay legible beside the trailer.</figcaption>
        </figure>
        <figure class="capture-card">
          <img src="${shot("settings-subtitles")}" srcset="${shotSrcset("settings-subtitles", 1920)}" sizes="(max-width: 860px) 92vw, 560px" width="1920" height="1080" loading="lazy" decoding="async" alt="Velvet Subtitles settings screen showing Minimal, Glass, Cinema, and High Contrast caption styles with a live preview.">
          <figcaption class="dolly-caption"><strong>Text &amp; bitmap captions.</strong> Strips gaudy embedded styling while preserving italics, speakers, SFX, and PGS/VobSub tracks.</figcaption>
        </figure>
      </div>
    </div>
  </div>
</section>

<!-- Beat 5: Tonight & Radar — Real living-room features -->
<section class="beat beat-tonight" id="tonight" data-beat="tonight" data-beat-dye="ochre" aria-labelledby="tonight-title">
  <div class="wrap">
    <div class="beat-head">
      <p class="micro-caps beat-kicker">Thoughtful living-room details</p>
      <h2 id="tonight-title">“We should be asleep by eleven.”</h2>
      <p class="section-lede">Time lenses filter your shelves by when the credits actually roll. Household profiles keep everyone’s place separate, and Release Radar watches upcoming titles quietly until a verified copy fits your TV.</p>
    </div>

    <div class="tonight-grid">
      <div class="tonight-panel" data-lens-stage data-lens="ends-11">
        <div class="panel-top">
          <div>
            <p class="micro-caps">Tonight’s Screening Plan</p>
            <h3 class="tonight-sub">Pick by bedtime, not endless rows</h3>
          </div>
          <span class="tonight-clock tabular">Now · 8:42 PM</span>
        </div>

        <div class="segmented segmented-compact" role="radiogroup" aria-label="Time lens">
          <button type="button" class="seg-btn is-active" role="radio" aria-checked="true" data-lens-btn="ends-11">Ends Before 11 PM</button>
          <button type="button" class="seg-btn" role="radio" aria-checked="false" data-lens-btn="under-95">Under 95 Minutes</button>
          <button type="button" class="seg-btn" role="radio" aria-checked="false" data-lens-btn="miniseries">One-Weekend Miniseries</button>
          <button type="button" class="seg-btn" role="radio" aria-checked="false" data-lens-btn="all">All</button>
        </div>

        <ul class="lens-list" data-lens-list>
          ${EVENING_FILMS.map(
            (film) => html`<li class="lens-row${film.endsBefore11 ? "" : " is-dimmed"}" data-lens-row data-ends11="${film.endsBefore11 ? "true" : "false"}" data-under95="${film.under95 ? "true" : "false"}" data-miniseries="${film.miniseries ? "true" : "false"}">
              <div class="lens-row-main">
                <strong>${film.title}</strong>
                <span>${film.episodeLabel ?? `${film.year} · ${film.runtime}`}</span>
              </div>
              <span class="lens-end tabular">Ends at ${film.endsAt}</span>
            </li>`,
          )}
        </ul>
      </div>

      <div class="tonight-panel" data-radar-stage data-profile="everyone" data-radar="armed">
        <div class="panel-top">
          <div>
            <p class="micro-caps">Household profiles &amp; Release Radar</p>
            <h3 class="tonight-sub">Separate places, zero accidental alerts</h3>
          </div>
        </div>

        <div class="profile-strip" role="radiogroup" aria-label="Household profile">
          <button type="button" class="profile-chip is-active" role="radio" aria-checked="true" data-profile-btn="everyone">Everyone</button>
          <button type="button" class="profile-chip" role="radio" aria-checked="false" data-profile-btn="alex">Alex · Optical 5.1</button>
          <button type="button" class="profile-chip" role="radio" aria-checked="false" data-profile-btn="sam">Sam · Subtitles On</button>
        </div>

        <p class="profile-readout" data-profile-readout>Shared living-room queue · Resume Dune: Part Two at 1:10:22 · Household profiles keep separate history, saved titles, and audio preferences.</p>

        <div class="radar-box">
          <div class="radar-box-head">
            <div>
              <p class="micro-caps radar-kicker">Release Radar</p>
              <p class="radar-film">Upcoming 4K release · Dune: Messiah</p>
            </div>
            <button type="button" class="pill-toggle is-active" data-radar-toggle aria-pressed="true">Radar on</button>
          </div>
          <p class="radar-status" data-radar-status>Watching for a verified copy that plays cleanly on Living Room TV. Appears in <strong>Newly Ready</strong> once confirmed—saving a title alone leaves Radar off.</p>
        </div>
      </div>
    </div>
  </div>
</section>

<!-- Beat 6: Watch Here Handoff + 5-Dye Swatch Book + Dolly Felt Clip -->
<section class="beat beat-handoff" id="handoff" data-beat="handoff" data-beat-dye="ochre" aria-labelledby="handoff-title">
  <div class="wrap">
    <div class="beat-head beat-head-split">
      <div>
        <p class="micro-caps beat-kicker">Phone remote &amp; bedside player</p>
        <h2 id="handoff-title">10:50. <span class="nowrap">Take the rest to bed.</span></h2>
      </div>
      <p class="section-lede">Open Velvet in Safari or Chrome on your phone—nothing to install. Type with a real keyboard, glide across the wool-felt Velvet Pad, or tap <strong>This phone</strong> to catch the movie in bed with <strong>Late-night audio</strong> and built-in subtitles.</p>
    </div>

    <div class="handoff-stage" data-handoff-stage data-handoff="tv">
      <div class="handoff-devices">
        <div class="handoff-tv">
          <div class="handoff-device-bar">
            <span class="micro-caps">Living Room TV</span>
            <span class="handoff-badge" data-tv-state-badge>Playing · 1:10:22</span>
          </div>
          <div class="handoff-tv-screen">
            <img src="${shot("playback-osd")}" srcset="${shotSrcset("playback-osd", 1920)}" sizes="(max-width: 860px) 92vw, 660px" width="1920" height="1080" loading="lazy" decoding="async" alt="Dune: Part Two playing in the living room before handoff to the phone.">
            <div class="handoff-tv-dim" aria-hidden="true">
              <p class="micro-caps">Paused after phone caught playback</p>
              <p class="handoff-tv-dim-title">Playing on your phone</p>
            </div>
          </div>
          <div class="handoff-tv-scrubber">
            <span class="tabular" data-tv-time>1:10:22</span>
            <span class="handoff-bar"><span class="handoff-bar-fill"></span></span>
            <span class="tabular">2:46:00</span>
          </div>
        </div>

        <div class="handoff-bridge" aria-hidden="true">
          <span class="handoff-chip tabular" data-handoff-chip>−5s · 1:10:17</span>
          <span class="handoff-arrow">→</span>
        </div>

        <div class="handoff-phone">
          <div class="handoff-device-bar">
            <span class="micro-caps">Phone · Safari / Chrome</span>
            <span class="handoff-badge" data-phone-state-badge>Companion Remote</span>
          </div>
          <div class="handoff-phone-card">
            <div class="handoff-phone-now">
              <div>
                <p class="handoff-phone-title">Dune: Part Two</p>
                <p class="handoff-phone-spec tabular" data-phone-spec>Living Room · 1:10:22 · Ends at 11:28 PM</p>
              </div>
              <button type="button" class="button button-primary handoff-cta" data-handoff-action>This phone</button>
            </div>

            <div class="handoff-confirm" data-handoff-confirm hidden>
              <p>Catch playback on this phone at <strong class="tabular">1:10:17</strong> (−5s)? The living-room TV stays running until your first frame lands.</p>
              <div class="handoff-confirm-actions">
                <button type="button" class="button button-primary" data-handoff-commit>Watch here</button>
                <button type="button" class="button" data-handoff-cancel>Keep on TV</button>
              </div>
            </div>

            <div class="handoff-bedside" data-handoff-bedside hidden>
              <div class="handoff-bedside-video">
                <span class="bedside-tag">Watch Here · Original video</span>
                <span class="bedside-time tabular">1:10:17 · First frame landed</span>
              </div>
              <div class="bedside-controls">
                <button type="button" class="pill-toggle is-active" data-nightmix-toggle aria-pressed="true">Late-night audio · On</button>
                <div class="sleep-pills" role="group" aria-label="Sleep timer">
                  <button type="button" class="sleep-pill" data-sleep-btn="off" aria-pressed="false">Off</button>
                  <button type="button" class="sleep-pill" data-sleep-btn="15m" aria-pressed="false">15m</button>
                  <button type="button" class="sleep-pill is-active" data-sleep-btn="30m" aria-pressed="true">30m</button>
                  <button type="button" class="sleep-pill" data-sleep-btn="45m" aria-pressed="false">45m</button>
                  <button type="button" class="sleep-pill" data-sleep-btn="end" aria-pressed="false">End</button>
                </div>
              </div>
              <p class="bedside-note" data-bedside-note>Late-night audio softens explosions and lifts voices. Sleep pauses after 30m without marking watched—Doze Rewind takes you right back.</p>
              <div class="handoff-confirm-actions">
                <button type="button" class="button" data-handoff-return>Send back to TV</button>
              </div>
            </div>

            <div class="handoff-pad-preview">
              <img class="handoff-remote-img" src="${shot("web-remote-compact")}" width="780" height="1688" loading="lazy" decoding="async" alt="Velvet Phone Remote showing the felt Velvet Pad touchpad and Watch Here controls.">
            </div>
          </div>
        </div>
      </div>

      <p class="handoff-explainer" data-handoff-explainer>Step through the real handoff: tap <strong>This phone</strong>, confirm <strong>Watch here</strong>, and watch the TV stay live until the phone catches the stream five seconds earlier.</p>
    </div>

    <!-- 5-Dye Swatch Book + Dolly Macro Felt Clip -->
    <div class="swatch-stage" id="swatch-book" data-swatch-stage>
      <div class="swatch-copy">
        <p class="micro-caps beat-kicker">The couch, not the curtain</p>
        <h3>Five curated upholstery dyes.</h3>
        <p>Instead of harsh neon or muddy auto-tints, Velvet shifts gently between five warm wool dyes matched to what you’re watching—settling back to Velvet Oxblood when idle. Tap any swatch below to see the remote and this page re-dye.</p>

        <div class="felt-swatches" role="radiogroup" aria-label="Velvet 5-dye Swatch Book">
          ${SWATCH_BOOK.map(
            (sw, index) => html`<button type="button" class="felt-swatch${index === 1 ? " is-active" : ""}" role="radio" aria-checked="${index === 1 ? "true" : "false"}" data-felt="${sw.dye}" data-swatch-btn="${sw.dye}" data-swatch-film="${sw.film}" data-swatch-name="${sw.name}" data-swatch-note="${sw.note}">
              <span class="felt-swatch-tile" aria-hidden="true"></span>
              <span class="felt-swatch-label">
                <strong>${sw.name}</strong>
                <span>${sw.film}</span>
              </span>
            </button>`,
          )}
        </div>

        <p class="swatch-readout" data-swatch-readout><strong>Warm Ochre</strong> · <em>Dune: Part Two</em> — Arrakis sand &amp; warm gold</p>
      </div>

      <div class="swatch-visuals">
        <div class="swatch-phone-stack">
          ${SWATCH_BOOK.map(
            (sw, index) => html`<img class="swatch-phone-img${index === 1 ? " is-active" : ""}" data-swatch-img="${sw.dye}" src="${shot(sw.screen)}" width="780" height="1688" loading="lazy" decoding="async" alt="${sw.alt}">`,
          )}
        </div>

        <figure class="dolly-card dolly-card-compact" data-dolly-card>
          <div class="dolly-frame">
            <video class="dolly-video" data-dolly-video playsinline muted preload="none" poster="${media("dolly-felt-ochre-poster.jpg")}" width="1280" height="720" aria-label="Macro 3D push across Velvet's pressed wool felt Velvet Pad shifting from Velvet Oxblood into Warm Ochre for Dune: Part Two.">
              <source src="${media("dolly-felt-ochre.mp4")}" type="video/mp4">
            </video>
            <button type="button" class="dolly-replay" data-dolly-replay hidden>Replay macro</button>
          </div>
          <figcaption class="dolly-caption"><strong>Pressed wool felt, not flat glass.</strong> Brushed wool texture on the Velvet Pad shifts cleanly with whatever you’re watching.</figcaption>
        </figure>
      </div>
    </div>
  </div>
</section>

<!-- Beat 7: Bridges — Existing setups + Away from home -->
<section class="beat beat-bridges" id="features" data-beat="bridges" data-beat-dye="oxblood" aria-labelledby="bridges-title">
  <div class="wrap">
    <div class="beat-head">
      <p class="micro-caps beat-kicker">Fits your house, and travels with you</p>
      <h2 id="bridges-title">Keep what you already run. <span class="nowrap">Reach it anywhere.</span></h2>
      <p class="section-lede">You don’t have to rebuild your library or abandon your server. Pick your current setup to see exactly what carries over—or turn on Tailscale to reach your home Brain from a hotel without opening a single port.</p>
    </div>

    <div class="bridges-layout">
      <div class="bridges-setups">
        <p class="micro-caps bridges-label">Already use one of these?</p>
        ${guideList()}
      </div>

      <aside class="away-teaser">
        <p class="micro-caps away-teaser-kicker">Away from home</p>
        <h3>A hotel, and still your couch.</h3>
        <p>Turn on Tailscale on your home computer and your phone or travel stick. Your browser connects straight to your home Brain—Velvet never opens your home to the public internet, and your address stays in your browser.</p>
        <p class="away-teaser-actions">
          <a class="button button-primary" href="/away">Open the Away launcher</a>
        </p>
      </aside>
    </div>

    <ul class="compat-strip" aria-label="Supported devices, platforms, and existing setups">
      <li><strong>TVs</strong> Android TV 9+ · Google TV · Fire TV (Fire OS 7+) · LG webOS <span class="micro-caps preview-tag">Preview</span></li>
      <li><strong>Browser</strong> Safari or Chrome on any phone, tablet, or laptop (nothing to install)</li>
      <li><strong>Home computer</strong> Linux, macOS, and Windows</li>
      <li class="compat-links"><strong>Guides</strong> ${guideLinks()}</li>
    </ul>
  </div>
</section>

<!-- Beat 8: Install Velvet — Sequential 2-step flow + Closing Nap x Oxblood Felt Band -->
<section class="beat beat-install" id="install" data-beat="install" data-beat-dye="oxblood" aria-labelledby="install-title">
  <div class="wrap">
    <div class="beat-head">
      <p class="micro-caps beat-kicker">Set it up once</p>
      <h2 id="install-title">Install Velvet</h2>
      <p class="section-lede">Step 1: install Velvet on a computer that stays on. Step 2: open it on your TV or phone—screens on your Wi-Fi find it on their own.</p>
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
</section>

<!-- Closing tactile brand band: interactive Nap x Oxblood pressed wool felt -->
<div class="felt-band" data-felt-band aria-label="Velvet Nap and Oxblood signature band">
  <canvas class="felt-canvas" data-felt-canvas aria-hidden="true"></canvas>
  <div class="wrap felt-band-inner">
    <p class="felt-band-wordmark" aria-hidden="true">velvet</p>
    <p class="felt-band-caption">The couch, not the curtain. Brush the nap or jump back to <a href="#install">install</a>.</p>
  </div>
</div>`;

  return layout({
    title: "Velvet · Pick a movie. Press OK.",
    description:
      "Run Velvet once on a computer at home. Unifies your libraries and sources, picks the right 4K copy for your TV and soundbar, and follows you to your phone.",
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
