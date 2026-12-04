import { html, type Markup } from "./html.ts";

/** Bump when site.css or site.js changes so browsers pick up the new file. */
const ASSET_VERSION = "4";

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
<link rel="preload" href="/assets/fonts/inter-variable.woff2" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="/assets/fonts/newsreader-display.woff2" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="/assets/site.css?v=${ASSET_VERSION}">
<script src="/assets/site.js?v=${ASSET_VERSION}"></script>
${options.turnstile ? html`<script src="https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit" async defer></script>` : ""}
</head>
<body class="${options.bodyClass}">
<a class="skip-link" href="#main">Skip to content</a>
<header class="nav">
  <div class="wrap nav-row">
    <a class="nav-mark" href="/" aria-label="Velvet home"><img src="/assets/brand/velvet-wordmark-dark.svg" alt="Velvet" width="114" height="44"></a>
    <nav aria-label="Primary">${options.nav}</nav>
  </div>
</header>
<main id="main">
${options.main}
</main>
<footer class="footer">
  <div class="wrap footer-row">
    <p class="footer-note">Velvet is free, open-source software. It is not affiliated with Amazon, Google, LG, or AFTVnews.</p>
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
