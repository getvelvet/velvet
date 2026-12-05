import { html, type Markup } from "./html.ts";

/** Bump when site.css or site.js changes so browsers pick up the new file. */
const ASSET_VERSION = "6";

export interface LayoutOptions {
  title: string;
  description: string;
  path: string;
  origin: string;
  repoUrl: string;
  bodyClass: string;
  /** Loads the Turnstile script; only pages that render a widget ask for it. */
  turnstile?: boolean;
  noindex?: boolean;
  nav: Markup;
  main: Markup;
}

/**
 * Master Velvet v3 lockup (Notched Swatch + Syne 800 lowercase wordmark), paths copied verbatim
 * from assets/brand/velvet-lockup-dark.svg. The swatch halves carry .wordmark-swatch-against and
 * .wordmark-swatch-sheen so the mark re-dyes seamlessly with the active Swatch Book dye.
 */
const LOCKUP_SVG = html`<svg class="brand-lockup" viewBox="0 0 614.7 128.0" width="134" height="28" aria-hidden="true" focusable="false">
  <g transform="translate(14,14) scale(1.0)">
    <path class="wordmark-swatch-against" d="M18.75 6.25 H81.25 C88.15 6.25 93.75 11.85 93.75 18.75 V81.25 C93.75 88.15 88.15 93.75 81.25 93.75 H59.375 L50 81.25 L40.625 93.75 H18.75 C11.85 93.75 6.25 88.15 6.25 81.25 V18.75 C6.25 11.85 11.85 6.25 18.75 6.25 Z"/>
    <path class="wordmark-swatch-sheen" d="M18.75 6.25 H81.25 C88.15 6.25 93.75 11.85 93.75 18.75 V21.875 L15.625 93.75 H18.75 C11.85 93.75 6.25 88.15 6.25 81.25 V18.75 C6.25 11.85 11.85 6.25 18.75 6.25 Z"/>
  </g>
  <g transform="translate(132,96.5)">
    <path class="wordmark-letters" d="M51.00 -9.00 L39.60 -9.20 L64.80 -49.00 L91.30 -49.00 L56.40 0.00 L33.80 0.00 L0.50 -49.00 L26.90 -49.00 L51.00 -9.00 Z M159.90 -17.60 L183.50 -17.60 Q182.60 -11.80 177.75 -7.50 Q172.90 -3.20 163.65 -0.85 Q154.40 1.50 140.10 1.50 Q125.00 1.50 114.05 -0.90 Q103.10 -3.30 97.20 -9.00 Q91.30 -14.70 91.30 -24.40 Q91.30 -34.00 97.05 -39.75 Q102.80 -45.50 113.70 -48.00 Q124.60 -50.50 140.10 -50.50 Q155.30 -50.50 165.00 -47.80 Q174.70 -45.10 179.30 -39.05 Q183.90 -33.00 183.70 -22.70 L115.70 -22.70 Q116.20 -20.10 118.55 -17.90 Q120.90 -15.70 125.85 -14.35 Q130.80 -13.00 139.10 -13.00 Q147.70 -13.00 153.25 -14.20 Q158.80 -15.40 159.90 -17.60 Z M139.10 -36.00 Q128.50 -36.00 122.95 -33.70 Q117.40 -31.40 116.40 -29.10 L160.40 -29.10 Q159.70 -31.70 154.80 -33.85 Q149.90 -36.00 139.10 -36.00 Z M189.20 -69.00 L213.20 -69.00 L213.20 0.00 L189.20 0.00 L189.20 -69.00 Z M266.20 -9.00 L254.80 -9.20 L280.00 -49.00 L306.50 -49.00 L271.60 0.00 L249.00 0.00 L215.70 -49.00 L242.10 -49.00 L266.20 -9.00 Z M375.10 -17.60 L398.70 -17.60 Q397.80 -11.80 392.95 -7.50 Q388.10 -3.20 378.85 -0.85 Q369.60 1.50 355.30 1.50 Q340.20 1.50 329.25 -0.90 Q318.30 -3.30 312.40 -9.00 Q306.50 -14.70 306.50 -24.40 Q306.50 -34.00 312.25 -39.75 Q318.00 -45.50 328.90 -48.00 Q339.80 -50.50 355.30 -50.50 Q370.50 -50.50 380.20 -47.80 Q389.90 -45.10 394.50 -39.05 Q399.10 -33.00 398.90 -22.70 L330.90 -22.70 Q331.40 -20.10 333.75 -17.90 Q336.10 -15.70 341.05 -14.35 Q346.00 -13.00 354.30 -13.00 Q362.90 -13.00 368.45 -14.20 Q374.00 -15.40 375.10 -17.60 Z M354.30 -36.00 Q343.70 -36.00 338.15 -33.70 Q332.60 -31.40 331.60 -29.10 L375.60 -29.10 Q374.90 -31.70 370.00 -33.85 Q365.10 -36.00 354.30 -36.00 Z M400.40 -49.00 L459.20 -49.00 L459.20 -34.00 L400.40 -34.00 L400.40 -49.00 Z M417.80 -64.00 L441.80 -64.00 L441.80 0.00 L417.80 0.00 L417.80 -64.00 Z"/>
  </g>
</svg>`;

const FOOTER_MARK_SVG = html`<svg class="footer-swatch" viewBox="0 0 100 100" width="20" height="20" aria-hidden="true" focusable="false">
  <path class="wordmark-swatch-against" d="M18.75 6.25 H81.25 C88.15 6.25 93.75 11.85 93.75 18.75 V81.25 C93.75 88.15 88.15 93.75 81.25 93.75 H59.375 L50 81.25 L40.625 93.75 H18.75 C11.85 93.75 6.25 88.15 6.25 81.25 V18.75 C6.25 11.85 11.85 6.25 18.75 6.25 Z"/>
  <path class="wordmark-swatch-sheen" d="M18.75 6.25 H81.25 C88.15 6.25 93.75 11.85 93.75 18.75 V21.875 L15.625 93.75 H18.75 C11.85 93.75 6.25 88.15 6.25 81.25 V18.75 C6.25 11.85 11.85 6.25 18.75 6.25 Z"/>
</svg>`;

export function layout(options: LayoutOptions): string {
  const canonical = `${options.origin}${options.path}`;
  const page = html`<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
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
<link rel="preload" href="/assets/fonts/plus-jakarta-sans-variable.woff2" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="/assets/fonts/syne-variable.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/assets/site.css?v=${ASSET_VERSION}">
<script src="/assets/site.js?v=${ASSET_VERSION}"></script>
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
      <p class="footer-note">Velvet is free, open-source software. It is not affiliated with Amazon, Google, LG, or AFTVnews.</p>
    </div>
    <ul class="footer-links">
      <li><a href="${options.repoUrl}">GitHub</a></li>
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
