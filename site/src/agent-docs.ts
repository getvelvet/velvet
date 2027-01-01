// What getvelvet.tv says to agents and crawlers: /llms.txt, /llms-full.txt, the setup skill and
// its discovery index, the sitemap, and the Markdown twins of / and /away. Everything here is
// the same public information as the pages, in a form that needs no HTML scraping.

import { PROVIDER_PACK_URL } from "./env.ts";
import { GUIDE_PATHS } from "./pages/guides.ts";
import { groupCode } from "./pages/home.ts";
import {
  PROFILE_SKILL_DESCRIPTION,
  PROFILE_SKILL_NAME,
  PROFILE_SKILL_SHA256,
  SKILL_DESCRIPTION,
  SKILL_MD,
  SKILL_NAME,
  SKILL_SHA256,
} from "./skill-text.ts";

export interface AgentDocsModel {
  origin: string;
  repoUrl: string;
  repoSlug: string;
  /** Validated Downloader code (digits only), or null while it has not been minted. */
  downloaderCode: string | null;
}

// ---- Responses and content negotiation -------------------------------------------------------

export function textResponse(body: string, contentType: string, init: { cacheControl?: string; vary?: string } = {}): Response {
  const headers = new Headers({
    "Content-Type": `${contentType}; charset=utf-8`,
    "Cache-Control": init.cacheControl ?? "public, max-age=300",
    "X-Content-Type-Options": "nosniff",
  });
  if (init.vary) headers.set("Vary", init.vary);
  return new Response(body, { headers });
}

export function markdownResponse(body: string, init: { cacheControl?: string; vary?: string } = {}): Response {
  return textResponse(body, "text/markdown", init);
}

/** The q-value an Accept header gives one exact media type, or null when it does not name it. */
function acceptQuality(accept: string, type: string): number | null {
  let best: number | null = null;
  for (const part of accept.split(",")) {
    const [media, ...params] = part.split(";").map((piece) => piece.trim().toLowerCase());
    if (media !== type) continue;
    const raw = params.find((param) => /^q\s*=/.test(param))?.replace(/^q\s*=\s*/, "");
    // A malformed weight counts as a refusal rather than a preference.
    const q = raw === undefined ? 1 : /^(?:0(?:\.\d{0,3})?|1(?:\.0{0,3})?)$/.test(raw) ? Number(raw) : 0;
    best = Math.max(best ?? 0, q);
  }
  return best;
}

/**
 * True only when the client names text/markdown and does not prefer text/html to it. Wildcards
 * never count, so a browser, curl, or a link preview sending a catch-all still gets the page.
 */
export function prefersMarkdown(request: Request): boolean {
  const accept = request.headers.get("Accept") ?? "";
  const markdown = acceptQuality(accept, "text/markdown") ?? 0;
  return markdown > 0 && markdown >= (acceptQuality(accept, "text/html") ?? 0);
}

// ---- Shared sections -------------------------------------------------------------------------

const GOLDEN_RULE = `**The Golden Secret Rule:** never ask for, read, print, or pass along a credential. That covers provider API keys, debrid tokens, custom addon URLs (they embed keys), Jellyfin/Plex/WebDAV tokens or passwords, \`secrets.toml\`, and \`admin.token\`. Credentials stay out of agent context via three channels: \`velvet-brain auth <realdebrid|trakt> --no-wait --json\` (device-code approval on the provider's site), \`velvet-brain setup-url --json\` (the user pastes keys/URLs into their own brain's setup page), or host-only CLI commands the user runs in their own terminal (\`velvet-brain addon add\` / \`velvet-brain adapter add\`, reading secrets from hidden stdin). If a user pastes a key into chat, do not use it or repeat it; suggest they rotate it. \`velvet-brain doctor --json\` reports health without showing values.`;

function installSection(m: AgentDocsModel): string {
  return `### Linux and macOS

\`\`\`bash
curl -fsSL ${m.origin}/install.sh | bash
\`\`\`

Linux x86_64 / arm64 with glibc 2.28 or newer, macOS 11 or newer on Apple silicon or Intel. SHA-256 verified, no \`sudo\`.

### Windows 10 / 11 x64 (PowerShell)

\`\`\`powershell
irm ${m.origin}/install.ps1 | iex
\`\`\`

SHA-256 verified, no administrator rights.

### Docker (Linux, host networking)

\`\`\`bash
git clone --depth 1 ${m.repoUrl}.git ~/velvet
cd ~/velvet && mkdir -p config data
VELVET_UID=$(id -u) VELVET_GID=$(id -g) docker compose up -d
docker compose exec velvet velvet setup-url --json
\`\`\`

Create \`config\` and \`data\` yourself so your user owns them, and pass \`VELVET_UID\` / \`VELVET_GID\` on every \`docker compose up\`. Plugins persist in \`/data/plugins\` (\`./data/plugins\` on the host), so installed ones survive image upgrades. On macOS or Windows use the native installer: Docker Desktop cannot pass TV discovery (mDNS) to the LAN.`;
}

function setupSection(): string {
  return `\`\`\`bash
"$HOME/.local/bin/velvet-brain" setup --non-interactive --json   # Windows: velvet-brain setup --non-interactive --json
\`\`\`

Idempotent. Writes the config, installs and starts the background service (systemd, launchd, or Task Scheduler), and returns JSON whose \`setup.setup_url\` is a private, short-lived link. Give that link to the user, unchanged, so they can add their own keys. Check progress with \`velvet-brain doctor --json\` and follow its \`next_steps\`.

Velvet is ready to play when \`needs_setup\` is \`false\` and the user's chosen source is healthy: TMDb plus a debrid slot or a Stremio addon that supplies video links (including AIOStreams), or local movie folders (\`library\`), or a Jellyfin/Plex/WebDAV server (\`adapter\`). Note that \`doctor --json\` exits \`1\` while setup is incomplete — parse its JSON and follow \`next_steps\`.`;
}

function providerPackSection(): string {
  return `The core install ships TMDb, Trakt, and AniList. Stream and debrid plugins come from the optional companion pack:

\`\`\`bash
velvet-brain plugin install ${PROVIDER_PACK_URL} --json
# Docker:
docker compose exec velvet velvet plugin install ${PROVIDER_PACK_URL} --json
\`\`\``;
}

function mcpSection(): string {
  return `\`velvet-brain mcp\` is a local stdio MCP server. Run it on the brain host, where it authenticates itself.

Claude Code:

\`\`\`bash
claude mcp add velvet --scope user -- velvet-brain mcp
\`\`\`

Claude Desktop (\`claude_desktop_config.json\`), Cursor (\`~/.cursor/mcp.json\`), Gemini CLI (\`~/.gemini/settings.json\`):

\`\`\`json
{ "mcpServers": { "velvet": { "command": "velvet-brain", "args": ["mcp"] } } }
\`\`\`

Codex (\`~/.codex/config.toml\`):

\`\`\`toml
[mcp_servers.velvet]
command = "velvet-brain"
args = ["mcp"]
\`\`\`

OpenCode (\`opencode.json\`):

\`\`\`json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": { "velvet": { "type": "local", "command": ["velvet-brain", "mcp"], "enabled": true } }
}
\`\`\`

Desktop apps often start with a short \`PATH\`; if the command is not found, use the absolute path to \`velvet-brain\`. With Docker, use command \`docker\` and args \`["exec", "-i", "velvet-brain", "velvet", "mcp"]\`.`;
}

function tvSection(m: AgentDocsModel): string {
  const host = new URL(m.origin).host;
  const code = m.downloaderCode ? `enter code \`${groupCode(m.downloaderCode)}\` (or the address \`${host}/apk\`)` : `enter the address \`${host}/apk\``;
  return `TVs find the brain on their own over mDNS when they share its network. Ask before installing anything on a TV.

- **Fire TV, Google TV, Android TV, by hand:** install the Downloader app by AFTVnews and ${code}.
- **Over ADB** (package \`tv.getvelvet\`):

\`\`\`bash
curl -fsSLo velvet-tv.apk ${m.origin}/apk
velvet-brain tv sideload <tv-ip> --apk ./velvet-tv.apk --brain-url http://<brain-lan-ip>:7420 --json
# or with plain adb:
adb connect <tv-ip>:5555
adb install -r velvet-tv.apk
\`\`\`

- **LG webOS 6 or newer (preview):** switch on Developer Mode on the TV, then from a computer that has its SSH key (\`~/.config/velvet/webos_tv_key\`, or pass \`--key PATH\`):

\`\`\`bash
git clone --depth 1 ${m.repoUrl}.git ~/velvet
cd ~/velvet
curl -fsSLo velvet-webos.ipk ${m.repoUrl}/releases/latest/download/velvet-webos.ipk
bash scripts/sideload-webos.sh --ipk velvet-webos.ipk --tv <tv-ip>
\`\`\`

- **Phone, tablet, laptop:** nothing to install. Open \`http://<brain-lan-ip>:7420/remote\`.`;
}

function awaySection(m: AgentDocsModel): string {
  return `Velvet is reached away from home over Tailscale, on the brain's computer and on the phone or laptop. Run \`velvet-brain doctor --json\`; when \`tailscale.state\` is \`"running"\`, tell the user to switch Tailscale on and open \`<tailscale_url>/remote\`. ${m.origin}/away is a launcher that remembers the address in the user's own browser. Never port-forward 7420 to the internet, and never send the user's Tailscale address to a third party.`;
}

function linksSection(m: AgentDocsModel): string {
  return `- [llms-full.txt](${m.origin}/llms-full.txt): this guide plus the CLI and MCP reference and the whole setup playbook
- [SKILL.md](${m.origin}/SKILL.md): the velvet-setup skill on its own (\`npx skills add ${m.repoSlug} --skill ${SKILL_NAME} -y\`)
- [PROFILE.md](${m.origin}/PROFILE.md): the velvet-profile skill for profiling unsupported hosts, NASes, or TV hardware (\`npx skills add ${m.repoSlug} --skill ${PROFILE_SKILL_NAME} -y\`)
- [Agent Skills index](${m.origin}/.well-known/agent-skills/index.json)
- [CLI, MCP, and HTTP contract](${m.repoUrl}/blob/master/docs/AGENT-SETUP.md)
- [Architecture](${m.repoUrl}/blob/master/docs/ARCHITECTURE.md)
- [Plugins and custom addons](${m.repoUrl}/blob/master/docs/PLUGINS.md)
- [Provider pack](https://github.com/getvelvet/provider-pack)
- [Source](${m.repoUrl})`;
}

const SUMMARY = `Velvet is a free, open-source (AGPL-3.0) home cinema. One program, \`velvet-brain\`, runs on a computer that stays on; TVs, phones, and laptops connect to it. No Velvet account.`;

// ---- Documents -------------------------------------------------------------------------------

export function renderLlms(m: AgentDocsModel): string {
  return `# Velvet

> ${SUMMARY}

You are probably here to set Velvet up for someone. Install, run \`setup\`, hand over the link it prints, then add a TV. Use \`--json\` on every command. Ask before using \`sudo\`, opening firewall ports, or installing an app on a TV.

${GOLDEN_RULE}

## 1. Install the brain

${installSection(m)}

## 2. Set it up

${setupSection()}

## 3. Add stream and debrid plugins (optional)

${providerPackSection()}

## 4. Add a screen

${tvSection(m)}

## CLI overview

| Command | What it does |
| --- | --- |
| \`velvet-brain setup --non-interactive --json\` | Config, background service, and setup link in one step |
| \`velvet-brain doctor --json --probe\` | Fresh provider checks and addon sample searches. For routine status, omit \`--probe\`. |
| \`velvet-brain setup-url --json\` | A fresh 15-minute link for adding keys |
| \`velvet-brain pair-url --json\` | A 5-minute single-use browser pairing link (for \`require_auth\` brains) |
| \`velvet-brain auth <realdebrid\\|trakt> --no-wait --json\` | Device-code sign-in |
| \`velvet-brain plugin list\\|install\\|remove\` | Manage plugins |
| \`velvet-brain library list\\|test\\|add\\|update\\|remove\\|rescan\` | The user's own movie folders |
| \`velvet-brain adapter list\\|add\\|test\\|sync\\|remove\` | Jellyfin, Plex, and WebDAV media servers (user runs \`add\`) |
| \`velvet-brain tv discover\\|sideload\\|profile\` | Find TVs, sideload the APK, or set audio output profile |
| \`velvet-brain service status\\|restart\\|uninstall\` | The background service |
| \`velvet-brain update --check --json\` | Check for a release; drop \`--check\` to install it |
| \`velvet-brain uninstall --dry-run --json\` | Preview removal; config and history are kept by default |

With Docker, use \`docker compose exec velvet velvet <command>\`.

## MCP setup

${mcpSection()}

## Away from home

${awaySection(m)}

## More

${linksSection(m)}
`;
}

/** A fence longer than any run of backticks inside, so embedded Markdown cannot close it early. */
function fenced(language: string, body: string): string {
  const longest = Math.max(2, ...[...body.matchAll(/`+/g)].map((run) => run[0].length));
  const fence = "`".repeat(longest + 1);
  return `${fence}${language}\n${body}${body.endsWith("\n") ? "" : "\n"}${fence}`;
}

export function renderLlmsFull(m: AgentDocsModel): string {
  return `# Velvet: complete guide for agents

> ${SUMMARY}

This page stands alone: quick start, install layouts, CLI and MCP reference, TV and away-from-home setup, and the full setup playbook at the end. The short version is ${m.origin}/llms.txt.

${GOLDEN_RULE}

## Quick start

1. Install the brain (below).
2. Run \`velvet-brain setup --non-interactive --json\` and give the user \`setup.setup_url\`.
3. Install the provider pack if they want its stream and debrid plugins.
4. Poll \`velvet-brain doctor --json\` until \`needs_setup\` is \`false\` and the user's chosen source (TMDb + debrid/addon, local folders, or Jellyfin/Plex/WebDAV adapter) is ready. Add \`--probe\` once if a fresh check is needed. It can use indexer search quota.
5. Add a TV or open \`/remote\` on a phone.

## Install

${installSection(m)}

## Set up

${setupSection()}

## Provider pack

${providerPackSection()}

## Install layouts

| | Linux / macOS | Windows | Docker |
| --- | --- | --- | --- |
| Binary | \`~/.local/bin/velvet-brain\` (+ \`velvet\`) | \`%LOCALAPPDATA%\\Velvet\\bin\\velvet-brain.exe\` (+ \`velvet.exe\`) | \`/usr/local/bin/velvet-brain\` |
| Config | \`~/.config/velvet/velvet.toml\` | \`%APPDATA%\\Velvet\\velvet.toml\` | \`./config/velvet.toml\` → \`/config\` |
| Data | \`~/.local/share/velvet/data\` | \`%LOCALAPPDATA%\\Velvet\\data\` | \`./data\` → \`/data\` |
| Plugins | \`~/.local/share/velvet/plugins\` | \`%LOCALAPPDATA%\\Velvet\\plugins\` | \`./data/plugins\` → \`/data/plugins\` |
| Service | systemd user unit / launchd agent | Task Scheduler \`\\Velvet\\VelvetBrain\` | \`restart: unless-stopped\` |
| Run a command | \`velvet-brain <cmd>\` | \`velvet-brain <cmd>\` | \`docker compose exec velvet velvet <cmd>\` |

\`secrets.toml\` sits beside the config and \`admin.token\` in the data directory. Both are private: never open them. While the brain runs it holds a single-writer lock (\`velvet.db.lock\`) and runs \`velvet.db\` in SQLite WAL mode; use the CLI, MCP, or HTTP API rather than writing to the database directly.

Release assets have stable names under ${m.repoUrl}/releases/latest/download/: \`velvet-brain-{x86_64,aarch64}-unknown-linux-gnu.tar.gz\`, \`velvet-brain-{aarch64,x86_64}-apple-darwin.tar.gz\`, \`velvet-brain-x86_64-pc-windows-msvc.zip\`, \`velvet-tv.apk\`, \`velvet-webos.ipk\`, and \`SHA256SUMS.txt\`.

## CLI reference

Every command takes \`--json\` (one JSON document on stdout, logs on stderr) and \`--config PATH\`. Without \`--config\`, CLI commands and \`mcp\` use the per-user config (or \`/config/velvet.toml\` in Docker) and ignore untrusted working-directory \`./velvet.toml\`. Ambient env tokens (\`VELVET_ADMIN_TOKEN\`, \`VELVET_SETUP_TOKEN\`, \`VELVET_BEARER_TOKEN\` / \`VELVET_TOKEN\`) are sent to remote \`--brain\` origins only when \`VELVET_BRAIN_URL\` matches that exact origin. Exit codes: \`0\` success, \`1\` runtime failure (or incomplete setup on \`doctor\`), \`2\` usage or confirmation error. Ignore JSON fields you do not know, and branch on error codes rather than prose.

\`\`\`text
velvet-brain [serve] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--log-file PATH] [--no-web-remote]
velvet-brain setup [--no-service] [--no-open] [--non-interactive]
velvet-brain init
velvet-brain doctor [--brain URL] [--probe]
velvet-brain setup-url [--brain URL]
velvet-brain pair-url [--brain URL]
velvet-brain auth <realdebrid|trakt> [--brain URL] [--client-id ID] [--no-wait]
velvet-brain auth poll <realdebrid|trakt> SESSION_ID [--brain URL]
velvet-brain config get [KEY]
velvet-brain config set KEY VALUE
velvet-brain plugin list
velvet-brain plugin install SOURCE [--sha256 HEX]
velvet-brain plugin remove ID
velvet-brain addon list [--probe]
velvet-brain addon remove ID
velvet-brain library list [--brain URL]
velvet-brain library test PATH [--id ID] [--removable] [--sentinel NAME] [--brain URL]
velvet-brain library add PATH --name NAME --kind <movies|series|anime|mixed|videos> [--id ID] [--disabled] [--removable] [--sentinel NAME] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab] [--brain URL]
velvet-brain library update ID [--path PATH] [--name NAME] [--kind KIND] [--enable|--disable] [--removable|--fixed] [--sentinel NAME|--clear-sentinel] [--nfo-precedence <fallback|prefer-nfo>] [--own-tab|--no-own-tab] [--brain URL]
velvet-brain library remove ID [--brain URL]
velvet-brain library rescan [ID] [--brain URL]
velvet-brain adapter list [--probe]
velvet-brain adapter add ID --kind <jellyfin|plex|webdav> --url URL [--name NAME] [--username USER] [--user-id UID] [--allow-private-network] [--sync-watch-state] [--import-watch-state] [--tab-libraries NAME,...] [--timeout-ms N] [--no-validate]
velvet-brain adapter test ID
velvet-brain adapter sync ID [--brain URL]
velvet-brain adapter remove ID
velvet-brain tv discover
velvet-brain tv sideload HOST [--apk PATH] [--brain-url URL]
velvet-brain tv profile DEVICE_ID --audio-output <optical_spdif|hdmi_earc|stereo_pcm> [--max-bitrate-mbps N] [--name NAME] [--brain URL]
velvet-brain import <redlight|json> PATH [--brain URL] [--dry-run] [--batch-size N] [--dump-json PATH]
velvet-brain service install [--systemd|--launchd|--schtasks] [--print-only]
velvet-brain service status|restart|uninstall [--systemd|--launchd|--schtasks]
velvet-brain update [--check] [--version TAG] [--allow-downgrade] [--no-restart]
velvet-brain uninstall [--dry-run] [--purge-data] [--yes] [--keep-binary]
velvet-brain mcp [--brain URL]
\`\`\`

- \`addon add\` and \`adapter add\` read secret URLs/tokens/passwords from stdin, so the user runs them in their own terminal or uses the setup page. Agents do not.
- \`doctor\` fields to read: \`needs_setup\`, \`slots[].status\` (\`missing\`, \`unchecked\`, \`ok\`, \`invalid\`, \`unreachable\`), \`plugins[]\`, \`addons[].playback_links\`, \`addons[].recent_plays\`, \`devices[]\`, \`lan_url\`, \`tailscale_url\`, \`next_steps[]\`. \`unreachable\` means a network or provider outage, not a bad key.
- \`uninstall --purge-data\` erases config and watch history. Use it only when the user asks for exactly that.

## MCP reference

${mcpSection()}

| Tool | Purpose |
| --- | --- |
| \`velvet_doctor\` | Health, slots, devices, adapters, \`next_steps\` |
| \`velvet_get_setup_url\` | Link for the user to add keys, addon URLs, and adapters |
| \`velvet_get_pair_url\` | Mint a 5-minute single-use browser pairing link (\`require_auth\` brains) |
| \`velvet_start_device_auth\` / \`velvet_poll_device_auth\` | Real-Debrid or Trakt sign-in |
| \`velvet_list_devices\` | Connected TVs and remotes |
| \`velvet_set_device_audio_profile\` | \`optical_spdif\`, \`hdmi_earc\`, or \`stereo_pcm\` for one TV |
| \`velvet_test_resolve\` | Find and rank streams for a title without playing it |
| \`velvet_search\` | Find a title (bounded compact metadata) |
| \`velvet_plan\` / \`velvet_plan_status\` | Preview or inspect a TV action plan |
| \`velvet_commit\` / \`velvet_play_on_tv\` | Change what is on a TV. Only when the user asked |
| \`velvet_import_history\` | Import canonical watch history (entries or relative path) |
| \`velvet_list_local_libraries\` / \`velvet_test_local_library\` / \`velvet_rescan_local_library\` | Inspect, pre-flight test, and rescan local media folders |
| \`velvet_list_adapters\` / \`velvet_sync_adapter\` | Inspect display-safe Jellyfin/Plex/WebDAV adapters and trigger sync |
| \`velvet_list_plugins\` / \`velvet_install_plugin\` / \`velvet_remove_plugin\` | List, SHA-256-verified HTTPS install, or remove Wasm plugins |
| \`velvet_update_status\` | Read-only cached release update status |

## HTTP

The brain listens on \`http://<brain>:7420\`. \`GET /health\` is open; \`GET /api/v1\` lists the rest. Errors are \`{ "code", "error", "hint" }\`: branch on \`code\` and show \`hint\` to the user.

## Add a screen

${tvSection(m)}

If a TV cannot find the brain, give it the address once over ADB:

\`\`\`bash
adb shell am broadcast -n tv.getvelvet/.ProvisioningReceiver -a tv.getvelvet.ACTION_PROVISION \\
  -f 0x20 --es brain_url http://<brain-lan-ip>:7420
\`\`\`

## Away from home

${awaySection(m)}

## Links

${linksSection(m)}

## Setup playbook (velvet-setup SKILL.md)

The skill, verbatim. Also served at ${m.origin}/SKILL.md.

${fenced("markdown", SKILL_MD)}
`;
}

/** The Markdown twin of /. */
export function renderHomeMarkdown(m: AgentDocsModel): string {
  return `# Velvet

**Pick a movie. Press OK.**

${SUMMARY} Velvet brings your local folders, Jellyfin, Plex, WebDAV, and compatible stream addons onto one wall across Android TV, Google TV, Fire TV, an LG webOS preview, and any phone or laptop browser.

Playback is direct play only: when multiple releases exist, Velvet ranks them against each TV's hardware decoder and soundbar (marking Optical native, Heavy for optical, or Audio unverified) and starts a native copy instead of re-encoding video. For Watch Here in a phone or laptop browser, the Brain remuxes the container (\`-c:v copy\`, never re-encoding video) and can downmix surround audio to stereo AAC or Late-night audio. If you only have a single local, Jellyfin, or Plex file in a video codec an older TV cannot decode, Velvet will not transcode it on the fly.

## Install

- Linux and macOS: \`curl -fsSL ${m.origin}/install.sh | bash\`
- Windows 10 / 11 (PowerShell): \`irm ${m.origin}/install.ps1 | iex\`
- With an AI agent: \`npx skills add ${m.repoSlug} --skill ${SKILL_NAME} -y\`

Then run \`velvet-brain setup\` (agents: \`velvet-brain setup --non-interactive --json\`). Docker, TVs, and everything else: ${m.origin}/llms.txt

${GOLDEN_RULE}

## More

- [Coming from Stremio, Jellyfin, Plex, Kodi, debrid, or your own files](${m.origin}/for)
- [Away from home](${m.origin}/away)
${linksSection(m)}
`;
}

/** The Markdown twin of /away. */
export function renderAwayMarkdown(m: AgentDocsModel): string {
  return `# Reach Velvet away from home

${awaySection(m)}

## First time

1. Install Tailscale on the home computer that runs Velvet.
2. Install Tailscale on this device and sign in to the same account.
3. Open \`http://<tailscale-address>:7420/remote\`, using the home computer's Tailscale address.

If Tailscale is not on the home computer yet, this has to wait until someone is home.

## If it does not open

1. Tailscale is switched on for this device.
2. It is signed in to the same account as the home computer.
3. The home computer is awake.
4. The hotel Wi-Fi sign-in is finished.

## On a hotel TV

Connect the stick to Wi-Fi, install and turn on Tailscale with the same account, then in Velvet open **Settings › Remote & Brain › Brain address** and enter \`http://100.x.y.z:7420\`.

## HTTPS and a shorter address

On the home computer:

\`\`\`bash
tailscale serve --bg 7420
velvet-brain config set brain.tailscale_url https://<machine>.<tailnet>.ts.net
\`\`\`

More: ${m.origin}/llms.txt
`;
}

/** Agent Skills discovery index: https://github.com/cloudflare/agent-skills-discovery-rfc */
export function agentSkillsIndex(origin: string): string {
  const index = {
    $schema: "https://schemas.agentskills.io/discovery/0.2.0/schema.json",
    skills: [
      {
        name: SKILL_NAME,
        type: "skill-md",
        description: SKILL_DESCRIPTION,
        url: `${origin}/SKILL.md`,
        digest: `sha256:${SKILL_SHA256}`,
      },
      {
        name: PROFILE_SKILL_NAME,
        type: "skill-md",
        description: PROFILE_SKILL_DESCRIPTION,
        url: `${origin}/PROFILE.md`,
        digest: `sha256:${PROFILE_SKILL_SHA256}`,
      },
    ],
  };
  return `${JSON.stringify(index, null, 2)}\n`;
}

export const SITEMAP_PATHS = ["/", ...GUIDE_PATHS, "/away", "/cla", "/llms.txt", "/llms-full.txt", "/SKILL.md", "/PROFILE.md"];

export function sitemapXml(origin: string): string {
  const escaped = origin.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const urls = SITEMAP_PATHS.map((path) => `  <url><loc>${escaped}${path}</loc></url>`).join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
${urls}
</urlset>
`;
}

export function robotsTxt(origin: string): string {
  return `User-agent: *\nDisallow: /api/\n\nSitemap: ${origin}/sitemap.xml\n`;
}
