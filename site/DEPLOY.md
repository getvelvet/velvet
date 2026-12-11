# Deploying getvelvet.tv

The runbook for `site/`. Six steps, about thirty minutes from scratch, most of it waiting
on DNS.

**Status: live.** `https://getvelvet.tv` is deployed with steps 1 to 6 done: the custom
domain, the D1 database, both GitHub registrations, the Turnstile widget, the secrets, and
the Downloader code are all in place, and their public identifiers are committed in
`wrangler.toml`. For a routine update, skip to [Updating](#updating). Steps 1 to 4 and 6
are kept as the record of how the account was set up and for rebuilding it elsewhere.

The Worker, the D1 schema, and every route are tested locally (`npm test`), and the code
fails closed while it is unconfigured: signing shows "Signing opens soon", the webhook
answers `503`, and no check is ever marked green without credentials. So a half-finished
deploy is safe to leave up.

Until the first public release of `getvelvet/velvet` exists, `/apk` and both install
scripts point at release assets GitHub answers `404` for. That is expected before launch.

## What gets deployed

One Cloudflare Worker (`velvet-site`) with static assets and one D1 database.

| Route | What it does |
| :--- | :--- |
| `GET /` | Launch page: install paths, captures, roadmap interest marks |
| `GET /apk` | `302` to the latest release APK on GitHub. A redirect, never a proxy |
| `GET /install.sh` | The brain installer for Linux and macOS, checksum-verified |
| `GET /install.ps1` | The brain installer for Windows 10/11 x64, checksum-verified |
| `GET /cla` | The contributor agreement and the signing form |
| `GET /api/cla/oauth/start`, `/callback` | GitHub sign-in for the signer |
| `POST /api/cla/sign` | Records a signature, re-checks that person's open pull requests |
| `POST /api/cla/signout` | Clears the 15-minute signing session |
| `POST /api/github/webhook` | Pull request events from the GitHub App |
| `POST /api/probe/vote`, `GET /api/probe/counts` | Roadmap interest marks |
| `GET /llms.txt`, `/llms-full.txt` | The setup guide as Markdown for AI agents, short and complete |
| `GET /SKILL.md`, `/.well-known/agent-skills/velvet-setup/SKILL.md` | The velvet-setup skill |
| `GET /PROFILE.md`, `/.well-known/agent-skills/velvet-profile/SKILL.md` | The velvet-profile hardware & environment profiling skill |
| `GET /.well-known/agent-skills/index.json` | Agent Skills discovery index, with each skill's SHA-256 |
| `GET /robots.txt`, `/sitemap.xml` | Keeps crawlers out of `/api/` and lists the public pages |

`/` and `/away` also answer in Markdown when a client's `Accept` header prefers `text/markdown` (responses include `Vary: Accept`; do not add a Cloudflare Cache Rule caching `/` or `/away` unless the cache key also varies on `Accept`).

Everything under `/assets/` is served by Workers Assets from `public/` before the Worker runs.

## Before you start

- Node 22.18 or newer.
- From `site/`: `npm install`, then `npm test` and `npm run typecheck`. Both should pass with
  no Cloudflare credentials.
- `npx wrangler login`, then `npx wrangler whoami`. Confirm the account is
  the one that owns the `getvelvet.tv` zone before any step that writes. If you belong to more than
  one account, export it for this shell:

  ```sh
  export CLOUDFLARE_ACCOUNT_ID=<your-account-id>
  ```

## 1. Domain

1. Register `getvelvet.tv` if it is not registered yet, and add it as a zone in the Cloudflare
   account above. Wait for the zone to show **Active**.
2. In `wrangler.toml`, keep the route (it is already there):

   ```toml
   routes = [{ pattern = "getvelvet.tv", custom_domain = true }]
   ```

   A custom domain creates the DNS record and certificate for you on deploy. Do not add an
   `A` or `CNAME` record for the apex by hand.

`SITE_ORIGIN` in `wrangler.toml` is already `https://getvelvet.tv`. Leave it. OAuth callbacks,
check-run links, and the same-origin checks are all built from it.

## 2. Database

```sh
npx wrangler d1 create velvet-site
```

Copy the `database_id` it prints into `wrangler.toml` as `database_id` (the live database's
id is already committed there; replace it only when rebuilding). Then create the tables:

```sh
npx wrangler d1 migrations apply velvet-site --remote
```

That applies both migrations and leaves five tables: `cla_signatures`, `cla_pr_checks`,
`cla_pr_comments`, `cla_sha_revisions`, and `demand_votes`. The database id is not a secret
and is fine to commit.

## 3. GitHub OAuth App, GitHub App, and Turnstile

Sign-in and webhook/check delivery are intentionally split across **two** separate GitHub registrations:
GitHub Apps cannot restrict user access tokens to `read:user` alone (a GitHub App user token inherits
the App's repository permissions), whereas a dedicated GitHub OAuth App enforces `scope=read:user`
strictly with zero repository access.

### 3a. GitHub OAuth App: "Velvet CLA Sign-In" (identity only)

Create it under the `getvelvet` organization (**Org Settings → Developer settings → OAuth Apps →
New OAuth App**).

| Field | Value |
| :--- | :--- |
| Application name | `Velvet CLA Sign-In` |
| Homepage URL | `https://getvelvet.tv/cla` |
| Authorization callback URL | `https://getvelvet.tv/api/cla/oauth/callback` |

Then:
1. Put the OAuth App's **Client ID** in `wrangler.toml` as `GITHUB_OAUTH_CLIENT_ID` (done).
2. **Generate a new client secret.** Keep it for step 4 (`GITHUB_OAUTH_CLIENT_SECRET`).

Sign-in asks GitHub for `read:user` and nothing else. The Worker reads the signer's numeric
user id and login once, then discards the token. It is never stored and never reaches the
browser.

### 3b. GitHub App: "Velvet CLA" (webhooks, Check Runs, PR comments)

Create it under the `getvelvet` organization (**Org Settings → Developer settings → GitHub Apps →
New GitHub App**).

| Field | Value |
| :--- | :--- |
| GitHub App name | `Velvet CLA` |
| Homepage URL | `https://getvelvet.tv/cla` |
| Callback URL | *(leave blank — sign-in uses the separate OAuth App above)* |
| Request user authorization (OAuth) during installation | Off |
| Webhook: Active | On |
| Webhook URL | `https://getvelvet.tv/api/github/webhook` |
| Webhook secret | A fresh random value: `openssl rand -hex 32`. Keep it for step 4 |
| Repository permissions: **Checks** | Read and write |
| Repository permissions: **Pull requests** | Read and write |
| Repository permissions: **Contents** | Read-only |
| Account permissions | None |
| Subscribe to events | **Pull request** only |
| Where can this GitHub App be installed? | Only on this account |

Then:

1. Put the **App ID** in `wrangler.toml` as `GITHUB_APP_ID` (done).
2. **Generate a private key.** GitHub downloads a `.pem` file. Keep it for step 4, outside
   the repository. The Worker accepts the file exactly as GitHub issues it (PKCS#1); no
   conversion is needed.
3. **Install App** on `getvelvet/velvet` only. Choose "Only select repositories".

### 3c. Turnstile

Cloudflare dashboard → **Turnstile → Add widget**. Hostname `getvelvet.tv`, mode
**Managed**. Put the **site key** in `wrangler.toml` as `TURNSTILE_SITE_KEY` (done). Keep the
**secret key** for step 4.

## 4. Secrets

Six secrets. Every one is set with `wrangler secret put` and none is ever written to a file
in this repository.

```sh
npx wrangler secret put GITHUB_APP_PRIVATE_KEY < path/to/velvet-cla.private-key.pem
npx wrangler secret put GITHUB_WEBHOOK_SECRET
npx wrangler secret put GITHUB_OAUTH_CLIENT_SECRET
npx wrangler secret put TURNSTILE_SECRET_KEY
openssl rand -base64 48 | npx wrangler secret put SESSION_SECRET
openssl rand -base64 48 | npx wrangler secret put IP_HASH_SALT
```

The three without input redirection prompt for the value; paste it there so it stays out of
your shell history. If wrangler says the Worker does not exist yet and offers to create it,
say yes.

| Secret | What it protects |
| :--- | :--- |
| `GITHUB_APP_PRIVATE_KEY` | Lets the Worker act as the App: publish the check, post the comment |
| `GITHUB_WEBHOOK_SECRET` | Proves a webhook delivery came from GitHub |
| `GITHUB_OAUTH_CLIENT_SECRET` | Completes `read:user`-only sign-in via the dedicated GitHub OAuth App |
| `TURNSTILE_SECRET_KEY` | Verifies the Turnstile challenge on the server |
| `SESSION_SECRET` | Signs the sign-in state and the 15-minute signing session |
| `IP_HASH_SALT` | Salts the one-way address hashes in D1 |

Delete the downloaded `.pem` once the secret is set. GitHub can always issue another.

Do not rotate `IP_HASH_SALT` casually. Interest marks are de-duplicated by that hash, so a
new salt lets earlier visitors be counted a second time. Rotating `SESSION_SECRET` only
signs people out of a form they have fifteen minutes to finish anyway.

## 5. Deploy and verify

```sh
npx wrangler deploy
```

Then check each surface:

```sh
curl -sI https://getvelvet.tv/ | head -n 1                    # HTTP/2 200
curl -sI https://getvelvet.tv/apk | grep -i -E '^(HTTP|location|cache-control)'
#   302, location: https://github.com/getvelvet/velvet/releases/latest/download/velvet-tv.apk,
#   cache-control: no-store
curl -fsSL https://getvelvet.tv/install.sh | bash -n && echo "installer parses"
curl -sI https://getvelvet.tv/install.ps1 | head -n 1         # HTTP/2 200
curl -sI https://getvelvet.tv/llms.txt | head -n 1            # HTTP/2 200
curl -sH 'Accept: text/markdown' https://getvelvet.tv/ | head -n 1   # # Velvet
curl -s https://getvelvet.tv/api/probe/counts                 # {"counts":{"tvos":0,...}}
```

Then the contributor flow, end to end:

1. In the GitHub App's settings, **Advanced → Recent Deliveries**. The `ping` should show
   `200` with `{"ok":true,"pong":true}`. A `401` means the webhook secret in GitHub and
   `GITHUB_WEBHOOK_SECRET` differ. A `503` means a secret from step 4 is missing.
2. Open `https://getvelvet.tv/cla`. It should offer **Sign in with GitHub**, not "Signing
   opens soon".
3. From a second GitHub account that has not signed, open a throwaway pull request. Within
   a few seconds it should get a `Velvet CLA` check marked **Action required** and one
   comment linking to the signing page.
4. Sign from that account. The check on the pull request should turn green without a new
   push, and the comment should update in place.
5. Close the throwaway pull request.

Last, make the check count: **Repository → Settings → Branches → branch protection for
`master` → Require status checks to pass**, and add `Velvet CLA`. Until that is on, the
check is advice.

## 6. Downloader code

Fire TV owners install the TV app by typing a short number into Downloader by AFTVnews.

1. Create a code for `https://getvelvet.tv/apk` with AFTVnews's URL shortener (the
   Downloader app's site explains where; you get back a number).
2. On a Fire TV, type the number into Downloader and confirm that the APK starts downloading.
3. Set it in `wrangler.toml`:

   ```toml
   DOWNLOADER_CODE = "3545682"
   ```

4. `npx wrangler deploy` again.

The live code is `3545682`. The site shows "Coming soon" in place of the code while the
variable is empty, and ignores any value that is not four to eight digits. Pointing the code at `/apk` and not at a GitHub URL means
the code never needs to change when a new version ships.

## What is stored

| Table | Columns | Notes |
| :--- | :--- | :--- |
| `cla_signatures` | GitHub user id, login, agreement version, time signed, the pull request they came from, address hash | No email, no name, no token |
| `cla_pr_checks` | Pull request number, user id, login, head commit, installation id, reason | Open holds only. Rows are removed when the check passes or the pull request closes |
| `cla_pr_comments` | Pull request number, comment id, comment body hash, claimed timestamp | Coordinates single-comment creation across concurrent webhook and signing runs |
| `cla_sha_revisions` | Head commit, revision counter, lease owner and expiry | Serializes check-run writes per commit. No personal data |
| `demand_votes` | Track, visitor hash, optional email, time | The email is given voluntarily, and no route returns it |

Addresses are stored only as an HMAC under `IP_HASH_SALT`, never in the clear.

To read interest counts, or the emails people left for a track:

```sh
npx wrangler d1 execute velvet-site --remote --command \
  "SELECT feature_key, COUNT(*) AS interested, COUNT(email) AS with_email FROM demand_votes GROUP BY feature_key"
npx wrangler d1 execute velvet-site --remote --command \
  "SELECT email, created_at FROM demand_votes WHERE feature_key = 'tvos' AND email IS NOT NULL"
```

To honour a deletion request for an email:

```sh
npx wrangler d1 execute velvet-site --remote --command \
  "UPDATE demand_votes SET email = NULL WHERE email = 'person@example.com'"
```

## How the CLA check decides

- People are identified by GitHub's numeric user id, so a renamed account keeps its signature.
- Everyone attached to a pull request must have signed the current agreement: the account
  that opened it, every commit author, and every `Co-authored-by` trailer.
- `0xBreadguy` passes without signing. So do `dependabot[bot]`, `github-actions[bot]`, and
  `renovate[bot]`.
- AI tools and agents cannot sign. A commit co-authored by an AI tool passes only when an
  authenticated human who has signed (or `0xBreadguy`) opened the pull request. A pull request
  opened by a non-infrastructure bot stays held even if commit emails or `Co-authored-by`
  trailers name a signed person: self-declared commit metadata never releases a bot-opened hold.
- Anything that cannot be tied to a GitHub account is treated as unsigned: an unknown email,
  a commit author GitHub could not link to an account, a trailer that will not parse, or a
  commit list GitHub truncated. Nothing fails open.

The lists live in `src/cla/evaluate.ts` (`INFRA_BOTS`, `AI_EMAILS`, `AI_LOGINS`). A new AI
tool that is not on the list is treated as an unknown author and held, which is the safe
direction to be wrong in.

### Limits worth knowing

- **Commit authorship is self-declared.** Git lets anyone write any author email or
  trailer, and GitHub maps emails to accounts without proof unless commits are signed. The
  only identity GitHub authenticates on a pull request is the account that opened it, which
  is why only the authenticated opener can satisfy human ownership. Keep review required on
  `master`, and if it ever matters, also require signed commits.
- **The check is per head commit.** A new push gets a fresh evaluation, and if multiple open
  pull requests share the same head commit, the check turns green only when every open pull
  request at that commit passes.
- **At most 250 commits are read per pull request.** Larger ones are held as unverified.
- **GitHub outages do not lose signatures.** If GitHub is unreachable while someone signs,
  the signature is kept and the pull request turns green on its next push or reopen.

## The agreement text

The page renders [`docs/legal/CLA.md`](../docs/legal/CLA.md) (baked into `src/cla/text.ts` by
`npm run sync-assets`), and each signature records the SHA-256 of the exact text the signer
read and submitted. Whenever `docs/legal/CLA.md` changes, run `npm run sync-assets`, commit the updated
`src/cla/text.ts`, and deploy; anyone with a stale tab open gets a `409` prompt to review the
new version before signing.
- **Changing the text asks everyone to sign again.** Any edit, even to whitespace, is a new
  version, and earlier signatures stop counting toward the check. That is deliberate. Settle
  the wording before launch, and leave `CLA_VERSION_SHA` empty unless you have a reason to
  pin it.
- The page links to `docs/legal/TRADEMARK.md` and describes the project licence. Check both against
  what the repository actually ships on launch day.

## Local development

```sh
cd site
npm install
npm test                 # the whole suite, in-memory SQLite, no network
npm run typecheck
npm run check-assets     # bundled assets still match their masters
```

To click through it in a browser:

```sh
npx wrangler d1 migrations apply velvet-site --local
npx wrangler dev
```

`wrangler dev` reads local-only values from `site/.dev.vars`, which git ignores. For the
roadmap form and the page layout, this is enough:

```ini
SESSION_SECRET=any-long-random-string-for-local-use-only
TURNSTILE_SITE_KEY=1x00000000000000000000AA
TURNSTILE_SECRET_KEY=1x0000000000000000000000000000000AA
```

Those two Turnstile values are Cloudflare's published always-pass test keys. They are not
credentials and they do not work on a real hostname. Never put a real secret in that file's
place in git, and never deploy with the test keys.

GitHub sign-in needs a real App, so the signing flow is covered by the test suite rather
than by local clicking. `test/helpers.ts` stands in for GitHub and Turnstile.

## Updating

- **Brand assets, fonts, captures:** edit the masters elsewhere in the repository, then
  `npm run sync-assets`. `npm run check-assets` fails when a bundled copy has drifted.
  The sync also renders a 960px copy of each hero TV capture (`screens/<name>-960.webp`) for
  phones; that step needs ImageMagick (`magick`), and the check fails if a capture changed
  without its copy being re-rendered.
- **Copy and layout:** `src/pages/`, `public/assets/site.css`. Bump `ASSET_VERSION` in
  `src/pages/layout.ts` when the stylesheet or script changes, so browsers fetch the new one.
- **Agent skills:** edit `skills/velvet-setup/SKILL.md` or `skills/velvet-profile/SKILL.md`, then `npm run gen-skill` (also part of
  `npm run sync-assets`) and commit `src/skill-text.ts`. The tests fail when it has drifted.
- **Schema:** add the next numbered file (`migrations/0003_*.sql`), then
  `npx wrangler d1 migrations apply velvet-site --remote` before deploying code that needs it.
- **Rollback:** `npx wrangler rollback` returns to the previous Worker version. D1 has
  point-in-time restore: `npx wrangler d1 time-travel restore velvet-site --timestamp=<when>`.

`site/` is excluded from the Docker build context, so none of this ships in the brain image
or the release tarballs.
