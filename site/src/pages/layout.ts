import { html, type Markup } from "./html.ts";

/** Bump when site.css, site.js, felt.js, or showcase.js changes so browsers pick up the new file. */
const ASSET_VERSION = "16";

export interface LayoutOptions {
  title: string;
  description: string;
  path: string;
  origin: string;
  repoUrl: string;
  bodyClass: string;
  /** Loads the deferred homepage showcase & interactive choreography bundle. */
  showcase?: boolean;
  /** Loads the Turnstile script; only pages that render a widget ask for it. */
  turnstile?: boolean;
  /** Adds a Sponsor link to the footer. */
  sponsorsUrl?: string;
  noindex?: boolean;
  nav: Markup;
  main: Markup;
}

/**
 * Master Velvet v3 lockup (Notched Swatch + Fraunces Soft SemiBold lowercase wordmark), paths copied verbatim
 * from assets/brand/velvet-lockup-dark.svg. The swatch halves carry .wordmark-swatch-against and
 * .wordmark-swatch-sheen so the mark re-dyes seamlessly with the active Swatch Book dye.
 */
const LOCKUP_SVG = html`<svg class="brand-lockup" viewBox="0 0 414 128" width="91" height="28" aria-hidden="true" focusable="false">
  <g transform="translate(14,14) scale(1.0)">
    <path class="wordmark-swatch-against" d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 93.75 18.75 V81.25 A12.5 12.5 0 0 1 81.25 93.75 H60.5 L50 77.5 L39.5 93.75 H18.75 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z"/>
    <path class="wordmark-swatch-sheen" d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 90.09 9.91 L9.91 90.09 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z"/>
    <path d="M6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 H81.25" fill="none" stroke="#E9DABB" stroke-opacity="0.48" stroke-width="3" stroke-linecap="round"/>
  </g>
  <g transform="translate(128,96)">
    <path class="wordmark-letters" d="M30.32 0.79 L25.65 0.79 Q23.64 0.79 22.29 -0.40 Q20.93 -1.59 19.93 -3.98 L6.25 -37.63 Q5.62 -39.27 5.04 -40.28 Q4.45 -41.29 3.55 -41.71 L2.12 -42.24 Q1.01 -42.93 0.50 -43.62 Q0.00 -44.31 0.00 -45.42 Q0.00 -46.91 0.93 -47.73 Q1.85 -48.55 3.45 -48.55 L24.59 -48.55 Q27.82 -48.55 27.82 -45.42 Q27.82 -44.25 27.11 -43.54 Q26.39 -42.82 25.17 -42.19 L23.64 -41.66 Q21.94 -41.02 21.65 -39.59 Q21.36 -38.16 22.31 -35.62 L33.71 -5.62 L30.26 -5.30 L41.87 -35.72 Q42.77 -38.05 42.35 -39.54 Q41.92 -41.02 40.28 -41.66 L38.58 -42.19 Q37.36 -42.82 36.76 -43.51 Q36.15 -44.20 36.15 -45.42 Q36.15 -46.91 37.07 -47.73 Q38.00 -48.55 39.64 -48.55 L53.00 -48.55 Q54.64 -48.55 55.57 -47.73 Q56.50 -46.91 56.50 -45.42 Q56.50 -44.36 56.02 -43.65 Q55.54 -42.93 54.38 -42.24 L52.95 -41.71 Q52.10 -41.29 51.33 -40.12 Q50.56 -38.95 49.29 -35.88 L36.09 -3.50 Q35.03 -1.06 33.58 -0.13 Q32.12 0.79 30.32 0.79 Z M102.08 -31.11 Q102.08 -27.61 100.09 -25.73 Q98.10 -23.85 94.45 -23.85 L64.55 -23.85 L64.55 -29.04 L84.48 -29.04 Q87.72 -29.04 87.72 -32.12 Q87.72 -36.99 85.28 -39.72 Q82.84 -42.45 79.08 -42.45 Q76.00 -42.45 73.62 -40.76 Q71.23 -39.06 69.83 -35.83 Q68.42 -32.59 68.42 -27.93 Q68.42 -18.66 72.85 -13.86 Q77.27 -9.06 84.43 -9.06 Q88.83 -9.06 92.19 -11.00 Q95.56 -12.93 97.41 -15.69 Q98.31 -16.64 98.95 -17.04 Q99.59 -17.44 100.22 -17.38 Q101.02 -17.38 101.57 -16.77 Q102.13 -16.16 102.08 -14.84 Q101.92 -10.71 99.22 -7.05 Q96.51 -3.39 91.74 -1.09 Q86.97 1.22 80.51 1.22 Q72.93 1.22 67.31 -1.93 Q61.69 -5.09 58.64 -10.71 Q55.60 -16.32 55.60 -23.69 Q55.60 -31.11 58.59 -36.99 Q61.59 -42.88 67.31 -46.27 Q73.03 -49.66 81.04 -49.66 Q87.40 -49.66 92.11 -47.22 Q96.83 -44.78 99.45 -40.57 Q102.08 -36.36 102.08 -31.11 Z M125.08 -75.15 L125.08 -11.18 Q125.08 -9.06 125.58 -8.19 Q126.09 -7.31 127.04 -6.89 L128.53 -6.41 Q129.59 -5.78 130.17 -5.04 Q130.75 -4.29 130.75 -3.13 Q130.75 -1.64 129.82 -0.82 Q128.90 0.00 127.25 0.00 L108.76 0.00 Q107.17 0.00 106.24 -0.82 Q105.31 -1.64 105.31 -3.13 Q105.31 -4.29 105.87 -5.04 Q106.42 -5.78 107.48 -6.41 L108.97 -6.89 Q109.98 -7.31 110.45 -8.19 Q110.93 -9.06 110.93 -11.18 L110.93 -63.97 Q110.93 -65.77 110.45 -66.54 Q109.98 -67.31 108.97 -67.63 L106.69 -67.84 Q105.63 -68.32 105.07 -68.98 Q104.52 -69.64 104.52 -70.70 Q104.52 -71.87 105.26 -72.69 Q106.00 -73.51 107.64 -74.15 L116.12 -77.27 Q118.08 -78.02 119.38 -78.39 Q120.68 -78.76 121.85 -78.76 Q123.38 -78.76 124.23 -77.78 Q125.08 -76.80 125.08 -75.15 Z M159.90 0.79 L155.24 0.79 Q153.22 0.79 151.87 -0.40 Q150.52 -1.59 149.51 -3.98 L135.84 -37.63 Q135.20 -39.27 134.62 -40.28 Q134.04 -41.29 133.14 -41.71 L131.71 -42.24 Q130.59 -42.93 130.09 -43.62 Q129.59 -44.31 129.59 -45.42 Q129.59 -46.91 130.51 -47.73 Q131.44 -48.55 133.03 -48.55 L154.18 -48.55 Q157.41 -48.55 157.41 -45.42 Q157.41 -44.25 156.69 -43.54 Q155.98 -42.82 154.76 -42.19 L153.22 -41.66 Q151.53 -41.02 151.24 -39.59 Q150.94 -38.16 151.90 -35.62 L163.29 -5.62 L159.85 -5.30 L171.45 -35.72 Q172.36 -38.05 171.93 -39.54 Q171.51 -41.02 169.87 -41.66 L168.17 -42.19 Q166.95 -42.82 166.34 -43.51 Q165.73 -44.20 165.73 -45.42 Q165.73 -46.91 166.66 -47.73 Q167.59 -48.55 169.23 -48.55 L182.59 -48.55 Q184.23 -48.55 185.16 -47.73 Q186.08 -46.91 186.08 -45.42 Q186.08 -44.36 185.61 -43.65 Q185.13 -42.93 183.96 -42.24 L182.53 -41.71 Q181.68 -41.29 180.92 -40.12 Q180.15 -38.95 178.88 -35.88 L165.68 -3.50 Q164.62 -1.06 163.16 -0.13 Q161.70 0.79 159.90 0.79 Z M231.66 -31.11 Q231.66 -27.61 229.68 -25.73 Q227.69 -23.85 224.03 -23.85 L194.14 -23.85 L194.14 -29.04 L214.07 -29.04 Q217.30 -29.04 217.30 -32.12 Q217.30 -36.99 214.86 -39.72 Q212.42 -42.45 208.66 -42.45 Q205.59 -42.45 203.20 -40.76 Q200.82 -39.06 199.41 -35.83 Q198.01 -32.59 198.01 -27.93 Q198.01 -18.66 202.43 -13.86 Q206.86 -9.06 214.01 -9.06 Q218.41 -9.06 221.78 -11.00 Q225.14 -12.93 227.00 -15.69 Q227.90 -16.64 228.54 -17.04 Q229.17 -17.44 229.81 -17.38 Q230.60 -17.38 231.16 -16.77 Q231.72 -16.16 231.66 -14.84 Q231.50 -10.71 228.80 -7.05 Q226.10 -3.39 221.33 -1.09 Q216.56 1.22 210.09 1.22 Q202.51 1.22 196.89 -1.93 Q191.28 -5.09 188.23 -10.71 Q185.18 -16.32 185.18 -23.69 Q185.18 -31.11 188.18 -36.99 Q191.17 -42.88 196.89 -46.27 Q202.62 -49.66 210.62 -49.66 Q216.98 -49.66 221.70 -47.22 Q226.42 -44.78 229.04 -40.57 Q231.66 -36.36 231.66 -31.11 Z M236.86 -41.60 L234.84 -42.03 Q233.68 -42.56 233.17 -43.38 Q232.67 -44.20 232.67 -45.37 Q232.67 -46.75 233.62 -47.65 Q234.58 -48.55 236.17 -48.55 L238.50 -48.55 Q239.56 -48.55 240.41 -49.18 Q241.26 -49.82 242.21 -51.52 L245.28 -57.61 Q246.29 -59.20 247.59 -60.10 Q248.89 -61.00 250.16 -61.00 Q251.64 -61.00 252.57 -60.08 Q253.50 -59.15 253.50 -57.29 L253.50 -15.69 Q253.50 -12.51 254.85 -10.86 Q256.20 -9.22 258.69 -9.22 Q260.18 -9.22 261.24 -9.75 Q262.30 -10.28 263.12 -11.02 Q263.94 -11.77 264.63 -12.30 Q265.32 -12.83 266.01 -12.77 Q266.80 -12.77 267.31 -12.08 Q267.81 -11.39 267.70 -10.02 Q267.65 -7.15 265.74 -4.61 Q263.83 -2.07 260.63 -0.50 Q257.42 1.06 253.45 1.06 Q246.71 1.06 243.06 -2.38 Q239.40 -5.83 239.40 -12.98 L239.40 -37.58 Q239.40 -39.38 238.82 -40.25 Q238.23 -41.13 236.86 -41.60 Z M247.83 -41.23 L247.83 -48.55 L264.47 -48.55 Q266.11 -48.55 267.01 -47.83 Q267.91 -47.12 267.91 -45.74 Q267.91 -43.83 266.22 -42.53 Q264.52 -41.23 260.76 -41.23 Z"/>
  </g>
</svg>`;

const FOOTER_MARK_SVG = html`<svg class="footer-swatch" viewBox="0 0 100 100" width="20" height="20" aria-hidden="true" focusable="false">
  <path class="wordmark-swatch-against" d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 93.75 18.75 V81.25 A12.5 12.5 0 0 1 81.25 93.75 H60.5 L50 77.5 L39.5 93.75 H18.75 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z"/>
  <path class="wordmark-swatch-sheen" d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 90.09 9.91 L9.91 90.09 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z"/>
  <path d="M6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 H81.25" fill="none" stroke="#E9DABB" stroke-opacity="0.48" stroke-width="3" stroke-linecap="round"/>
</svg>`;

export function layout(options: LayoutOptions): string {
  const canonical = `${options.origin}${options.path}`;
  const page = html`<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="format-detection" content="telephone=no, date=no, address=no, email=no">
<title>${options.title}</title>
<meta name="description" content="${options.description}">
<meta name="theme-color" content="#0A0908">
<meta name="color-scheme" content="dark">
${options.noindex ? html`<meta name="robots" content="noindex">` : html`<link rel="canonical" href="${canonical}">`}
<meta property="og:type" content="website">
<meta property="og:site_name" content="Velvet">
<meta property="og:title" content="${options.title}">
<meta property="og:description" content="${options.description}">
<meta property="og:url" content="${canonical}">
<meta property="og:image" content="${options.origin}/assets/brand/og-titlecard.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="675">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" href="/assets/brand/velvet-favicon-32.svg" type="image/svg+xml">
<link rel="alternate" type="text/markdown" href="/llms.txt" title="Markdown index for AI agents">
<link rel="preload" href="/assets/fonts/plus-jakarta-sans-variable.woff2" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="/assets/fonts/fraunces-variable.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/assets/site.css?v=${ASSET_VERSION}">
<script src="/assets/site.js?v=${ASSET_VERSION}"></script>
<script src="/assets/felt.js?v=${ASSET_VERSION}" defer></script>
${options.showcase ? html`<script src="/assets/showcase.js?v=${ASSET_VERSION}" defer></script>` : ""}
${options.turnstile ? html`<script src="https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit" async defer></script>` : ""}
</head>
<body class="${options.bodyClass}">
<a class="skip-link" href="#main">Skip to content</a>
<header class="nav">
  <div class="wrap nav-row">
    <a class="nav-mark" href="/" aria-label="Velvet home">${LOCKUP_SVG}</a>
    <nav aria-label="Primary">${options.nav}</nav>
  </div>
</header>
<main id="main">
${options.main}
</main>
<footer class="footer">
  <div class="wrap footer-row">
    <div class="footer-meta">
      <p class="footer-brand">${FOOTER_MARK_SVG}<span class="footer-name">velvet</span> <span class="dot" aria-hidden="true">·</span> <span class="caps">V1 Preview</span></p>
      <p class="footer-note">Velvet is free, open-source software. It is not affiliated with Amazon, Google, LG, Jellyfin, Plex, or AFTVnews.</p>
    </div>
    <ul class="footer-links">
      <li><a href="/for">Your setup</a></li>
      <li><a href="/away">Away from home</a></li>
      <li><a href="${options.repoUrl}">GitHub</a></li>
      ${options.sponsorsUrl ? html`<li><a href="${options.sponsorsUrl}">Sponsor</a></li>` : ""}
      <li><a href="${options.repoUrl}/blob/master/LICENSE">License</a></li>
      <li><a href="${options.repoUrl}/blob/master/docs/legal/TRADEMARK.md">Trademark</a></li>
      <li><a href="/cla">Contributor agreement</a></li>
      <li><a href="${options.repoUrl}/blob/master/.github/SECURITY.md">Security</a></li>
    </ul>
  </div>
</footer>
<div class="sr-only" id="live" role="status" aria-live="polite"></div>
</body>
</html>
`;
  return page.value;
}
