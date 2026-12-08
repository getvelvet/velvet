# Security Policy

## Reporting a Vulnerability

Please report security vulnerabilities privately through GitHub Security Advisories:

- **Report privately:** <https://github.com/getvelvet/velvet/security/advisories/new>

**Do not open a public GitHub issue or pull request for security bugs.** Include affected components/versions, clear reproduction steps (or a proof of concept), and the practical impact so we can verify and fix the issue quickly.

---

## Threat Model & Trust Boundaries

Velvet is a self-hosted, split-brain home streaming engine designed for trusted LANs and private Tailscale networks, while keeping untrusted external inputs (third-party metadata/scraper plugins, browser tabs on the same LAN, and remote CDN stream URLs) isolated behind explicit boundaries.

### 1. Brain HTTP & WebSocket Plane (`crates/velvet-brain`)

- **DNS-rebinding protection:** `require_trusted_host` validates the HTTP `Host` header before routing requests.
- **Browser `Origin` allowlist:** CORS and browser WebSocket upgrades (`/ws/remote`) only permit loopback, RFC1918 LAN, Tailscale CGNAT (`100.64.0.0/10`), and explicitly configured `lan_url` / `tailscale_url` origins — blocking arbitrary public web pages opened in a LAN browser from calling the brain.
- **Optional authentication (`require_auth = true` / `VELVET_REQUIRE_AUTH=1`, off by default for trusted home LANs):**
  - Pairing exchanges (`POST /api/v1/pairing/exchange`) are rate-limited to **5 requests per minute per IP**.
  - Separate pairing codes govern phone remotes (6-digit code) and TV enrollment (8-digit `tv-pairing-code` written to the private Brain data directory with mode `0600`).
  - Tokens are role-scoped (`remote` vs `device_id`-bound `tv`). Under `require_auth = true`, a paired `remote` bearer may also call admin/setup routes, while an enrolled `tv` bearer is blocked from admin/setup and remote-control routes, receives a redacted `pair_code` on `GET /api/v1/pairing` and `/api/v1/pairing/qr.svg` (preventing a compromised TV from self-escalating to an admin-capable `remote` bearer), and may only register/report state for its own `device_id`.
  - Browser WebSockets exchange their bearer at `POST /api/v1/ws/ticket` for a **single-use 30-second ticket** (`/ws/remote?ticket=...`) so durable bearer tokens stay out of URLs and proxy logs. HTTP tracing spans omit query strings.
  - When `require_auth = true`, public/bootstrap routes remain auth-exempt so the PWA shell, identity check, and TV image loaders work: `/health`, `/api/v1`, `/api/v1/setup/status`, `/api/v1/pairing` and `/api/v1/pairing/qr.svg` (redact `pair_code` for all unauthenticated callers, including loopback, and for enrolled `tv` bearers), `/api/v1/pairing/exchange`, `/api/v1/identity/challenge`, `/remote*`, and `/api/v1/artwork/*`.
- **Local admin & setup secret handling:**
  - Every `serve` boot generates a fresh 64-hex-character `<data_dir>/admin.token` (`0600`). Loopback alone does not grant admin access, and requests carrying `Forwarded` / `X-Forwarded-*` / `X-Real-IP` are never treated as local. (Before initial setup completes for the first time with `require_auth = false`, direct loopback/private-LAN callers without proxy headers may complete first-run setup.)
  - Setup links pass a short-lived reusable setup token strictly in the URL fragment (`/remote#setup?token=...`; 15-minute TTL for `setup-url`, 30-minute TTL for `first-run-setup.url`, all revoked once initial setup completes) with `Referrer-Policy: no-referrer` and `Cache-Control: no-store`; query-string `?setup_token=` parameters are rejected and stripped.
  - On Unix, `secrets.toml` is written atomically with mode `0600` and warned/repaired back to `0600` on startup (with sanitized TOML parse errors so keys are never echoed to logs), while `brain-identity.pk8` and `tv-pairing-code` are strictly required to be `0600` or startup fails.

### 2. Wasmtime 51 Plugin Sandbox (`crates/velvet-plugins`)

- **Capability-only network access:** Plugins receive no WASI filesystem, raw socket, or environment-variable access. Their sole host capability is `velvet:provider/http.fetch` over `https` (port `443`, no userinfo).
- **SSRF & redirect isolation:** Outbound hosts must appear in the plugin's declared `meta().allowed-hosts`, cannot be IP literals or local/internal names, only connect to **public IP addresses** (non-public DNS answers are filtered out and resolution fails if none remain), and only follow **same-origin redirects** (max 3 hops).
- **4-way `auth-slot` host-side credential injection:** Plugins never read API keys. Guests name an `auth-slot`, and the host injects the secret only when all four checks pass:
  1. The slot is known and configured by the user.
  2. The target URL's domain belongs to that slot.
  3. The plugin's implemented WIT world grants that slot's role (`catalog`/`metadata` vs `debrid`).
  4. The HTTP method and path prefix match the slot's route allowlist.
- **Secret redaction & resource bounds:** Any echo of a configured secret in HTTP responses or error strings is redacted before returning to guest memory. Each call runs in a fresh Wasmtime `Store` with memory (`128 MiB`), fetch count (`64`/call), payload size, timeout, and epoch-based CPU preemption caps.

### 3. Android TV / Fire TV Client (`client-tv/android`)

- **P-256 Brain identity pinning:** Every session starts with `POST /api/v1/identity/challenge`. The Brain signs a fresh 32-byte nonce and its `require_auth` state with its persisted P-256 ECDSA key, and the TV verifies the signature before sending other API calls or bearers. On `require_auth = false` brains the SHA-256 public-key fingerprint is pinned on first use (TOFU) in `brain-trust.json`; on `require_auth = true` brains it is persisted once 8-digit enrollment succeeds. Re-pinning requires deliberate ADB provisioning.
- **Release-build provisioning isolation:** Release builds ignore untrusted launcher intent extras (`brain_url`, `audio_output`) on `MainActivity`. Deliberate ADB provisioning goes through `ProvisioningReceiver`, which is gated by `android.permission.DUMP`.
- **Stream HTTP guard (`PlaybackHttp`):** Media3 playback and trailer HTTP requests enforce public-IP-only DNS resolution (rejecting any answer containing a non-public IP) and guarded redirects (max 5 hops, blocking scheme switches, stripping `Authorization` cross-origin, and disabling proxies). Only the configured Brain's exact `(scheme, host, port)` origin is exempted from public-IP DNS checks, and external redirects into the Brain are blocked.
- **Minimal attack surface:** Zero Google Play Services (`GMS`) or Firebase dependencies, and `android:allowBackup="false"` in `AndroidManifest.xml`.

---

## Deployment Caveats & Out of Scope

- **Plaintext HTTP/WS on trusted networks:** By default, `velvet-brain` serves plain HTTP and WebSocket on `:7420` (and the Android app enables `android:usesCleartextTraffic="true"`) for home LANs or Tailscale tailnets (where Tailscale encrypts traffic via WireGuard).
- **Direct public-internet exposure is unsupported:** Exposing `:7420` directly to the public internet without a TLS-terminating reverse proxy (`HTTPS`/`WSS`) and `require_auth = true` is out of scope. Over plain HTTP, an active on-path intermediary can observe or relay traffic, challenges, and credentials.
- **Third-party services:** Vulnerabilities or downtime in upstream metadata, scraper, or Debrid providers outside Velvet's codebase are out of scope.
