import { escapeHtml, html, trusted, type Markup } from "./html.ts";
import { layout } from "./layout.ts";

export type ClaError = "state" | "denied" | "github" | "session" | "confirm" | "turnstile" | "config" | "csrf" | "version_changed";

const ERROR_TEXT: Record<ClaError, string> = {
  state: "That sign-in link expired or didn’t match this browser. Start again from here.",
  denied: "GitHub sign-in was cancelled. Nothing was recorded.",
  github: "GitHub didn’t confirm the sign-in. Try again in a moment.",
  session: "Your sign-in timed out after 15 minutes. Sign in again to finish.",
  confirm: "Tick the confirmation before signing.",
  turnstile: "The human check didn’t pass. Try it once more.",
  config: "Signing isn’t switched on for this site yet. Nothing was recorded.",
  csrf: "That request didn’t come from this page. Reload and try again.",
  version_changed: "The agreement was updated while this page was open. Please review the current version and sign again.",
};

export function isClaError(value: string | null): value is ClaError {
  return value !== null && Object.prototype.hasOwnProperty.call(ERROR_TEXT, value);
}

export interface ClaModel {
  origin: string;
  repoUrl: string;
  repoSlug: string;
  markdown: string;
  version: string;
  sourcePath?: string;
  sourceUrl: string;
  pr: number | null;
  session: { id: number; login: string } | null;
  signature: { login: string; signedAt: string } | null;
  csrfToken: string | null;
  turnstileSiteKey: string | null;
  /** False until the OAuth client, session secret, and Turnstile secret are all configured. */
  ready: boolean;
  error: ClaError | null;
}

function resolveRepoMarkdownPath(raw: string, sourcePath: string): string | null {
  if (!/^[A-Za-z0-9._/-]+\.md$/.test(raw) || raw.startsWith("/")) return null;
  const baseParts = sourcePath.split("/").slice(0, -1).filter(Boolean);
  for (const segment of raw.split("/")) {
    if (segment === "" || segment === ".") continue;
    if (segment === "..") {
      if (baseParts.length === 0) return null;
      baseParts.pop();
    } else {
      baseParts.push(segment);
    }
  }
  return baseParts.length > 0 ? baseParts.join("/") : null;
}

function safeAgreementHref(raw: string, repoUrl: string, sourcePath: string): string | null {
  if (/^https:\/\/[^\s<>"]+$/.test(raw)) return raw;
  const resolved = resolveRepoMarkdownPath(raw, sourcePath);
  if (resolved) return `${repoUrl}/blob/master/${resolved}`;
  return null;
}

function inline(text: string, repoUrl: string, sourcePath: string): string {
  const escaped = escapeHtml(text)
    .replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>")
    .replace(/`([^`]+)`/g, "<code>$1</code>");
  return escaped.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, (full, label: string, rawHref: string) => {
    const href = safeAgreementHref(rawHref, repoUrl, sourcePath);
    return href ? `<a href="${escapeHtml(href)}">${label}</a>` : full;
  });
}

/** Renders the small Markdown subset the agreement uses: headings, paragraphs, bullet/ordered lists, links, bold, code. */
export function renderAgreement(
  markdown: string,
  repoUrl = "https://github.com/getvelvet/velvet",
  sourcePath = "",
): Markup {
  const out: string[] = [];
  let paragraph: string[] = [];
  let listTag: "ul" | "ol" | null = null;
  let items: string[] = [];
  const flush = () => {
    if (paragraph.length > 0) out.push(`<p>${inline(paragraph.join(" "), repoUrl, sourcePath)}</p>`);
    if (listTag && items.length > 0) {
      out.push(`<${listTag}>${items.map((item) => `<li>${inline(item, repoUrl, sourcePath)}</li>`).join("")}</${listTag}>`);
    }
    paragraph = [];
    listTag = null;
    items = [];
  };
  for (const line of markdown.split("\n")) {
    const heading = /^(#{1,3})\s+(.*)$/.exec(line);
    const bullet = /^[-*]\s+(.*)$/.exec(line);
    const ordered = /^\d+\.\s+(.*)$/.exec(line);
    if (heading) {
      flush();
      // The page supplies the h1; the document title is skipped and sections become h2.
      if (heading[1] !== "#") out.push(`<h2>${inline(heading[2]!, repoUrl, sourcePath)}</h2>`);
    } else if (bullet) {
      if (paragraph.length > 0 || listTag === "ol") flush();
      listTag = "ul";
      items.push(bullet[1]!);
    } else if (ordered) {
      if (paragraph.length > 0 || listTag === "ul") flush();
      listTag = "ol";
      items.push(ordered[1]!);
    } else if (line.trim() === "") {
      flush();
    } else if (items.length > 0) {
      items[items.length - 1] += ` ${line.trim()}`;
    } else {
      paragraph.push(line.trim());
    }
  }
  flush();
  return trusted(out.join("\n"));
}

function formatDate(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const months = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
  return `${date.getUTCDate()} ${months[date.getUTCMonth()]} ${date.getUTCFullYear()}`;
}

function signPanel(model: ClaModel): Markup {
  const prQuery = model.pr !== null ? `?pr=${model.pr}` : "";
  const prLine =
    model.pr !== null
      ? html`<p class="sign-pr">For pull request <a href="${model.repoUrl}/pull/${model.pr}">#${model.pr}</a></p>`
      : "";
  const error = model.error ? html`<p class="notice notice-error" role="alert">${ERROR_TEXT[model.error]}</p>` : "";

  if (model.signature) {
    return html`<div class="sign-done">
        <p class="caps sign-kicker sign-kicker-ok">Signed</p>
        <h2 id="sign-title">You’re covered.</h2>
        <p><strong>@${model.signature.login}</strong> signed this agreement on ${formatDate(model.signature.signedAt)}. It covers every pull request you make to ${model.repoSlug}.</p>
        <p>Pull requests that were waiting on you are re-checked automatically. Give the check a few seconds to turn green.</p>
        ${model.pr !== null ? html`<p><a class="button button-primary" href="${model.repoUrl}/pull/${model.pr}">Back to pull request #${model.pr}</a></p>` : html`<p><a class="button" href="${model.repoUrl}/pulls">Open pull requests</a></p>`}
        <form method="post" action="/api/cla/signout" class="signout"><button type="submit" class="link-button">Sign out of this page</button></form>
      </div>`;
  }

  if (!model.ready) {
    return html`<p class="caps sign-kicker">Sign</p>
      <h2 id="sign-title">Signing opens soon.</h2>
      ${error}
      <p>The agreement is final and you can read it now. Signing switches on when this site finishes its launch setup.</p>`;
  }

  if (!model.session) {
    return html`<p class="caps sign-kicker">Sign</p>
      <h2 id="sign-title">One signature covers every pull request.</h2>
      ${prLine}
      ${error}
      <ol class="sign-steps">
        <li class="is-current"><span class="step-n">1</span><div><h3>Sign in with GitHub</h3><p>Read-only. It asks for your GitHub profile and nothing else: no repositories, no email access.</p>
          </div><p class="step-wide"><a class="button button-primary button-block" href="/api/cla/oauth/start${prQuery}">Sign in with GitHub</a></p></li>
        <li><span class="step-n">2</span><div><h3>Confirm</h3><p>Tick one box to say you are the person responsible.</p></div></li>
        <li><span class="step-n">3</span><div><h3>Sign</h3><p>Pull requests that were waiting on you are re-checked right away.</p></div></li>
      </ol>`;
  }

  return html`<p class="caps sign-kicker">Sign</p>
      <h2 id="sign-title">One signature covers every pull request.</h2>
      ${prLine}
      ${error}
      <form method="post" action="/api/cla/sign" class="sign-form" data-sign ${model.turnstileSiteKey ? html`data-sitekey="${model.turnstileSiteKey}"` : ""}>
        <input type="hidden" name="csrf" value="${model.csrfToken ?? ""}">
        <input type="hidden" name="cla_version_sha" value="${model.version}">
        ${model.pr !== null ? html`<input type="hidden" name="pr" value="${model.pr}">` : ""}
        <ol class="sign-steps">
          <li class="is-done"><span class="step-n">1</span><div><h3>Signed in as @${model.session.login}</h3><p>GitHub user ID ${model.session.id}. This session ends in 15 minutes.</p></div></li>
          <li class="is-current"><span class="step-n">2</span><div><h3>Confirm</h3>
            <label class="confirm"><input type="checkbox" name="agree" value="yes" required>
              <span>I am the person who owns this GitHub account. I have read this agreement and I agree to it. I have reviewed, and I take responsibility for, everything submitted under my account, including work written by AI tools or agents.</span></label></div></li>
          <li class="is-current"><span class="step-n">3</span><div><h3>Sign</h3></div>
            <div class="step-wide">
              <div class="turnstile-slot" data-turnstile-slot></div>
              <noscript><p class="notice notice-error">The human check needs JavaScript. Switch it on for this page to sign.</p></noscript>
              <p><button type="submit" class="button button-primary button-block">Sign the agreement</button></p>
            </div></li>
        </ol>
      </form>
      <form method="post" action="/api/cla/signout" class="signout"><button type="submit" class="link-button">Not @${model.session.login}? Sign out</button></form>`;
}

export function renderCla(model: ClaModel): string {
  const nav = html`<ul class="nav-links">
      <li><a href="/">Home</a></li>
      <li><a href="${model.repoUrl}">GitHub</a></li>
    </ul>`;

  const main = html`<div class="cla-masthead">
  <div class="cla-drape" aria-hidden="true"></div>
  <div class="wrap">
    <p class="caps">Contributor License Agreement</p>
    <h1>Before your first pull request.</h1>
    <p class="hero-lede cla-lede">A short agreement that lets Velvet accept your work. You keep your copyright. If an AI tool or agent wrote the code, the person who signs answers for it.</p>
  </div>
</div>
<div class="wrap cla-layout">
  <article class="agreement" aria-labelledby="agreement-title">
    <p class="caps agreement-kicker" id="agreement-title">The agreement</p>
    ${renderAgreement(model.markdown, model.repoUrl, model.sourcePath ?? "")}
    <p class="agreement-version">Version <code>${model.version.slice(0, 12)}</code> <span class="dot">·</span> <a href="${model.sourceUrl}">Source text on GitHub</a></p>
  </article>
  <aside class="sign-panel" id="sign" aria-labelledby="sign-title">
    ${signPanel(model)}
  </aside>
</div>`;

  return layout({
    title: "Contributor License Agreement · Velvet",
    description: "Sign the Velvet Contributor License Agreement once with your GitHub account. You keep your copyright; one signature covers every pull request.",
    path: "/cla",
    origin: model.origin,
    repoUrl: model.repoUrl,
    bodyClass: "page-cla",
    turnstile: model.turnstileSiteKey !== null && model.session !== null && model.signature === null,
    noindex: model.pr !== null,
    nav,
    main,
  });
}

export function renderMessagePage(options: { origin: string; repoUrl: string; status: string; title: string; body: string }): string {
  const nav = html`<ul class="nav-links">
      <li><a href="/">Home</a></li>
      <li><a href="${options.repoUrl}">GitHub</a></li>
    </ul>`;
  const main = html`<section class="message">
  <div class="cla-drape" aria-hidden="true"></div>
  <div class="wrap">
    <p class="caps">${options.status}</p>
    <h1>${options.title}</h1>
    <p class="hero-lede">${options.body}</p>
    <p class="hero-actions"><a class="button button-primary" href="/">Back to the front page</a></p>
  </div>
</section>`;
  return layout({
    title: `${options.title} · Velvet`,
    description: options.body,
    path: "/",
    origin: options.origin,
    repoUrl: options.repoUrl,
    bodyClass: "page-message",
    noindex: true,
    nav,
    main,
  });
}
