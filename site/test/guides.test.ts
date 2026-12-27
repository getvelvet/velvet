import assert from "node:assert/strict";
import { test } from "node:test";
import worker from "../src/index.ts";
import { createApp, ORIGIN } from "./helpers.ts";

const SETUPS = ["stremio", "debrid", "jellyfin", "plex", "kodi", "local-libraries"];
const PAGES = ["/for", ...SETUPS.map((slug) => `/for/${slug}`)];

test("homepage and setup index make every individual audience guide discoverable", async () => {
  const app = createApp();
  for (const path of ["/", "/for"]) {
    const response = await app.request(path);
    assert.equal(response.status, 200);
    const body = await response.text();
    for (const slug of SETUPS) assert.ok(body.includes(`href="/for/${slug}"`), `${path} links to ${slug}`);
  }
  assert.equal(app.github.calls.length, 0);
});

test("audience pages have unique metadata, complete content, working section links and setup actions", async () => {
  const app = createApp();
  const titles = new Set<string>();
  for (const path of PAGES) {
    const response = await app.request(path);
    assert.equal(response.status, 200, path);
    assert.match(response.headers.get("Content-Type") ?? "", /^text\/html; charset=utf-8/);
    assert.equal(response.headers.get("Cache-Control"), "public, max-age=60");
    assert.equal(response.headers.get("Vary"), "Accept", path);
    const body = await response.text();
    assert.ok(body.includes(`rel="canonical" href="${ORIGIN}${path}"`), path);
    titles.add(/<title>(.*?)<\/title>/.exec(body)![1]!);
    assert.equal(body.match(/<h1\b/g)?.length, 1, path);
    assert.ok(body.includes('href="/#install"'), path);
    assert.ok(body.includes('href="/for"'), path);
    const ids = [...body.matchAll(/\bid="([^"]+)"/g)].map((match) => match[1]);
    assert.equal(new Set(ids).size, ids.length, `${path}: IDs are unique`);
    for (const match of body.matchAll(/href="#([^"]+)"/g)) {
      assert.ok(ids.includes(match[1]), `${path}: #${match[1]} points to content`);
    }
    if (path !== "/for") {
      for (const id of ["keep", "get", "setup", "know"]) assert.ok(ids.includes(id), `${path}: ${id}`);
      assert.ok(body.includes('aria-label="Breadcrumb"') && body.includes('aria-current="page"'), path);
      assert.ok(body.includes("/blob/master/docs/for-users/"), path);
    }
  }
  assert.equal(titles.size, PAGES.length);
  assert.equal(app.github.calls.length, 0, "guide rendering makes no outbound requests");
});

test("guides preserve the brand and strict HTML security headers", async () => {
  const app = createApp();
  for (const path of PAGES) {
    const response = await app.request(path);
    const csp = response.headers.get("Content-Security-Policy") ?? "";
    assert.match(csp, /default-src 'none'/);
    assert.match(csp, /frame-ancestors 'none'/);
    assert.ok(!csp.includes("unsafe-inline"));
    assert.equal(response.headers.get("X-Content-Type-Options"), "nosniff");
    const body = await response.text();
    assert.equal(body.match(/class="brand-lockup"/g)?.length, 1);
    assert.ok(body.includes('rel="icon" href="/assets/brand/velvet-favicon-32.svg"'));
    assert.ok(!/<script(?![^>]*\bsrc=)|<style\b|\sstyle="/i.test(body));
  }
});

test("guide routes support trailing slashes and HEAD, reject writes and unknown audiences", async () => {
  const app = createApp();
  for (const path of PAGES) {
    assert.equal((await app.request(`${path}/`)).status, 200, path);
    const head = await worker.fetch(new Request(`${ORIGIN}${path}`, { method: "HEAD" }), app.env);
    assert.equal(head.status, 200, path);
    assert.equal(await head.text(), "");
    const post = await app.request(path, { method: "POST" });
    assert.equal(post.status, 405, path);
    assert.equal(post.headers.get("Allow"), "GET, HEAD");
  }
  for (const path of ["/for/missing", "/for/constructor", "/for/__proto__", "/for/stremio/extra"]) {
    assert.equal((await app.request(path)).status, 404, path);
  }
});

test("audience copy keeps migration and playback limits next to the benefits", async () => {
  const app = createApp();
  const stremio = await (await app.request("/for/stremio")).text();
  assert.ok(stremio.includes("doesn’t import your Stremio account"));
  for (const slug of ["jellyfin", "plex"]) {
    const body = await (await app.request(`/for/${slug}`)).text();
    assert.ok(body.includes("private-network access"), slug);
    assert.ok(body.includes("each direction is a separate switch that stays off"), slug);
    assert.match(body, /never converts|doesn’t ask Plex to transcode/);
  }
  const kodi = await (await app.request("/for/kodi")).text();
  assert.ok(kodi.includes("configuration files don’t transfer"));
  const local = await (await app.request("/for/local-libraries")).text();
  assert.ok(local.includes("isn’t sent back to WebDAV"));
  assert.ok(local.includes("never transcodes video on the fly"));

  // Guard against recycled template boilerplate across audience guides.
  const bodies = await Promise.all(SETUPS.map(async (slug) => await (await app.request(`/for/${slug}`)).text()));
  for (const banned of ["stays light and responsive", "stays thin and responsive", "A calm, responsive way through your library"]) {
    for (const body of bodies) assert.ok(!body.includes(banned), `guide must not recycle boilerplate "${banned}"`);
  }
});

test("guides answer in Markdown to clients that ask for it, from the same copy as the page", async () => {
  const app = createApp();
  for (const path of PAGES) {
    const response = await app.request(path, { headers: { Accept: "text/markdown" } });
    assert.equal(response.status, 200, path);
    assert.equal(response.headers.get("Content-Type"), "text/markdown; charset=utf-8", path);
    assert.equal(response.headers.get("Vary"), "Accept", path);
    const body = await response.text();
    assert.match(body, /^# /, path);
    assert.ok(!/<(?:html|div|p|section)\b/.test(body), path);
  }
  const index = await (await app.request("/for", { headers: { Accept: "text/markdown" } })).text();
  for (const slug of SETUPS) assert.ok(index.includes(`(${ORIGIN}/for/${slug})`), slug);
  const plex = await (await app.request("/for/plex", { headers: { Accept: "text/markdown" } })).text();
  assert.match(plex, /^# If you run Plex\n/);
  for (const heading of ["What you keep", "What you get", "Setting it up", "Good to know"]) assert.ok(plex.includes(`## ${heading}\n`), heading);
  assert.ok(plex.includes("Velvet doesn’t ask Plex to transcode"));
});
