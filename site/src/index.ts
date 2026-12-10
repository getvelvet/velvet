// getvelvet.tv Worker: launch page, permanent APK redirect, install scripts, agent discovery,
// demand probe, and the CLA signer. Static files under /assets are served by Workers Assets before this runs.

import {
  agentSkillsIndex,
  markdownResponse,
  prefersMarkdown,
  renderAwayMarkdown,
  renderHomeMarkdown,
  renderLlms,
  renderLlmsFull,
  robotsTxt,
  sitemapXml,
  textResponse,
  type AgentDocsModel,
} from "./agent-docs.ts";
import { handleClaPage, handleOAuthCallback, handleOAuthStart, handleSign, handleSignOut, handleWebhook } from "./cla/routes.ts";
import { featureCounts, type FeatureCounts } from "./db.ts";
import { maintainerLogin, repoOf, repoUrl, siteOrigin, type Deps, type Env } from "./env.ts";
import { htmlResponse, jsonResponse, methodNotAllowed } from "./http.ts";
import { installPs1 } from "./install-ps1.ts";
import { installScript } from "./install-sh.ts";
import { renderAway } from "./pages/away.ts";
import { renderMessagePage } from "./pages/cla.ts";
import { renderHome } from "./pages/home.ts";
import { guideForSlug, renderGuide, renderGuideIndex, renderGuideIndexMarkdown, renderGuideMarkdown, type Guide } from "./pages/guides.ts";
import { handleProbeCounts, handleProbeVote } from "./probe.ts";
import { SKILL_MD, SKILL_NAME } from "./skill-text.ts";

const defaultDeps: Deps = {
  fetch: (input, init) => fetch(input, init),
  now: () => Date.now(),
};

export function downloaderCode(env: Env): string | null {
  const code = env.DOWNLOADER_CODE?.replace(/\s+/g, "") ?? "";
  return /^\d{4,8}$/.test(code) ? code : null;
}

export function apkUrl(env: Env): string {
  return `${repoUrl(env)}/releases/latest/download/velvet-tv.apk`;
}

function agentDocsModel(request: Request, env: Env): AgentDocsModel {
  const repo = repoOf(env);
  return {
    origin: siteOrigin(env, request),
    repoUrl: repoUrl(env),
    repoSlug: `${repo.owner}/${repo.name}`,
    downloaderCode: downloaderCode(env),
  };
}

/** Every representation of a page that is also offered as Markdown, so caches never mix the two. */
const VARY_ACCEPT = "Accept";

async function home(request: Request, env: Env): Promise<Response> {
  if (prefersMarkdown(request)) {
    return markdownResponse(renderHomeMarkdown(agentDocsModel(request, env)), { cacheControl: "public, max-age=60", vary: VARY_ACCEPT });
  }
  let counts: FeatureCounts = { tvos: 0, play_store: 0, media_adapters: 0, cloud_relay: 0 };
  try {
    counts = await featureCounts(env.DB);
  } catch {
    // The page still renders before the database exists; counts simply stay hidden.
  }
  const probe = new URL(request.url).searchParams.get("probe");
  const repo = repoOf(env);
  const body = renderHome({
    origin: siteOrigin(env, request),
    repoUrl: repoUrl(env),
    repoSlug: `${repo.owner}/${repo.name}`,
    sponsorsUrl: `https://github.com/sponsors/${maintainerLogin(env)}`,
    downloaderCode: downloaderCode(env),
    counts,
    turnstileSiteKey: env.TURNSTILE_SECRET_KEY && env.TURNSTILE_SITE_KEY ? env.TURNSTILE_SITE_KEY.trim() : null,
    notice: probe === "thanks" || probe === "error" ? probe : null,
  });
  return htmlResponse(body, { cacheControl: probe ? "no-store" : "public, max-age=60", headers: new Headers({ Vary: VARY_ACCEPT }) });
}

function away(request: Request, env: Env): Response {
  const cacheControl = "public, max-age=60";
  if (prefersMarkdown(request)) return markdownResponse(renderAwayMarkdown(agentDocsModel(request, env)), { cacheControl, vary: VARY_ACCEPT });
  const body = renderAway({ origin: siteOrigin(env, request), repoUrl: repoUrl(env) });
  return htmlResponse(body, { cacheControl, headers: new Headers({ Vary: VARY_ACCEPT }) });
}

/** /for and /for/<slug>: the setup index, or one guide. */
function guides(request: Request, env: Env, guide?: Guide): Response {
  const cacheControl = "public, max-age=60";
  const model = { origin: siteOrigin(env, request), repoUrl: repoUrl(env) };
  if (prefersMarkdown(request)) {
    return markdownResponse(guide ? renderGuideMarkdown(model, guide) : renderGuideIndexMarkdown(model), { cacheControl, vary: VARY_ACCEPT });
  }
  return htmlResponse(guide ? renderGuide(model, guide) : renderGuideIndex(model), { cacheControl, headers: new Headers({ Vary: VARY_ACCEPT }) });
}

function notFound(request: Request, env: Env): Response {
  const body = renderMessagePage({
    origin: siteOrigin(env, request),
    repoUrl: repoUrl(env),
    status: "Not found",
    title: "Nothing is showing here.",
    body: "That address doesn’t lead anywhere. The front page has the install paths and the gallery.",
  });
  return htmlResponse(body, { status: 404 });
}

type Method = "GET" | "POST";

export async function handleRequest(request: Request, env: Env, deps: Deps = defaultDeps): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname.length > 1 ? url.pathname.replace(/\/+$/, "") : url.pathname;
  const method = request.method === "HEAD" ? "GET" : request.method;

  const route = (allowed: Method, handler: () => Promise<Response> | Response): Promise<Response> | Response =>
    method === allowed ? handler() : methodNotAllowed(allowed === "GET" ? "GET, HEAD" : "POST");

  switch (path) {
    case "/":
      return route("GET", () => home(request, env));
    case "/for":
      return route("GET", () => guides(request, env));
    case "/away":
      return route("GET", () => away(request, env));
    case "/connect":
    case "/travel":
    case "/remote":
      return route("GET", () => new Response(null, { status: 302, headers: { Location: "/away", "Cache-Control": "no-store" } }));
    case "/apk":
      // A redirect, never a proxy: the TV downloads the signed APK straight from GitHub Releases.
      return route("GET", () => new Response(null, { status: 302, headers: { Location: apkUrl(env), "Cache-Control": "no-store" } }));
    case "/install.sh":
      return route(
        "GET",
        () =>
          new Response(installScript(repoOf(env)), {
            headers: {
              "Content-Type": "text/x-shellscript; charset=utf-8",
              "Cache-Control": "public, max-age=300",
              "X-Content-Type-Options": "nosniff",
            },
          }),
      );
    case "/install.ps1":
      return route(
        "GET",
        () =>
          new Response(installPs1(repoOf(env)), {
            headers: {
              "Content-Type": "text/plain; charset=utf-8",
              "Cache-Control": "public, max-age=300",
              "X-Content-Type-Options": "nosniff",
            },
          }),
      );
    case "/cla":
      return route("GET", () => handleClaPage(request, env, deps));
    case "/api/cla/oauth/start":
      return route("GET", () => handleOAuthStart(request, env, deps));
    case "/api/cla/oauth/callback":
      return route("GET", () => handleOAuthCallback(request, env, deps));
    case "/api/cla/sign":
      return route("POST", () => handleSign(request, env, deps));
    case "/api/cla/signout":
      return route("POST", () => handleSignOut(request, env));
    case "/api/github/webhook":
      return route("POST", () => handleWebhook(request, env, deps));
    case "/api/probe/vote":
      return route("POST", () => handleProbeVote(request, env, deps));
    case "/api/probe/counts":
      return route("GET", () => handleProbeCounts(env));
    case "/robots.txt":
      return route("GET", () => textResponse(robotsTxt(siteOrigin(env, request)), "text/plain", { cacheControl: "public, max-age=3600" }));
    case "/sitemap.xml":
      return route("GET", () => textResponse(sitemapXml(siteOrigin(env, request)), "application/xml", { cacheControl: "public, max-age=3600" }));
    case "/llms.txt":
      return route("GET", () => markdownResponse(renderLlms(agentDocsModel(request, env))));
    case "/llms-full.txt":
      return route("GET", () => markdownResponse(renderLlmsFull(agentDocsModel(request, env))));
    case "/SKILL.md":
    case `/.well-known/agent-skills/${SKILL_NAME}/SKILL.md`:
      return route("GET", () => markdownResponse(SKILL_MD));
    case "/.well-known/agent-skills/index.json":
      return route("GET", () => textResponse(agentSkillsIndex(siteOrigin(env, request)), "application/json"));
    default:
      if (path.startsWith("/for/")) {
        const guide = guideForSlug(path.slice("/for/".length));
        if (guide) return route("GET", () => guides(request, env, guide));
      }
      if (path.startsWith("/api/")) return jsonResponse({ ok: false, error: "not_found" }, { status: 404 });
      return notFound(request, env);
  }
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    try {
      const response = await handleRequest(request, env);
      // HEAD carries the headers of GET and no body.
      return request.method === "HEAD" ? new Response(null, { status: response.status, headers: response.headers }) : response;
    } catch {
      return new Response("Something went wrong on our side.\n", {
        status: 500,
        headers: { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" },
      });
    }
  },
};
