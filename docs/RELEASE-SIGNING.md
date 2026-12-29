# Release Signing & Distribution

How [`.github/workflows/release.yml`](../.github/workflows/release.yml) builds, signs, verifies, and packages Velvet Brain across Linux, macOS, Windows, and Android TV.

## Security & Isolation Architecture

- **Signing isolation:** Rust compilation (`brain`, `brain-macos`) runs with `permissions: contents: read` and zero signing secrets or OIDC tokens, so third-party `build.rs` scripts and proc-macros never execute in a job with signing credentials. Dedicated `sign-macos` and `sign-windows` jobs download the compiled binaries inside the **`release-signing`** GitHub Environment, sign, smoke-test, notarize, and package them.
- **macOS runner:** `verify-macos`, `brain-macos`, and `sign-macos` run in the `release-macos-build` or `release-signing` environment, both limited to `master` and `v*` tags. The ref decides the runner:
  - **`v*` tags** run on the self-hosted `velvet-release-macos`, a persistent Mac rather than a disposable VM. Its pre-job hook refuses any job that is not `release.yml` on a `v*` tag.
  - **Manual dispatches from `master`** run on GitHub-hosted `macos-15`, including a dispatch that names an existing tag in the `tag` input. To republish on the release Mac, dispatch the workflow from the tag itself.
  - **Shared machine:** on tag runs, the build and signing jobs use the same Mac. Signing secrets reach only `sign-macos`, but there is no fresh VM between the two as there is on Windows.
  - **Host state:** Rust uses throwaway `RUSTUP_HOME` and `CARGO_HOME` directories. Signing uses a temporary keychain, then restores the owner's keychain search list; it never changes the default or login keychain. The last step removes signing files and search-list entries that a killed run left in the runner's temp directory.
  - **Rosetta:** install it once with `softwareupdate --install-rosetta`. Without it, the job warns and checks the x86_64 binary's architecture and signature without booting it.
- **Three-state invariant** (shared across macOS, Windows, and Android dry runs):
  1. **Zero secrets configured (and no pin variable set)** → clean fallback (`ad-hoc` on macOS, `unsigned` on Windows, ephemeral key on Android **dry runs only**), clearly reported in the GitHub Release notes. **Published Android releases (`publish == true`) always fail closed** unless signing secrets and `ANDROID_RELEASE_CERT_SHA256` are both configured, preventing users from ever receiving a throwaway-signed APK that breaks future upgrades.
  2. **Partial secrets configured** → **fail loudly** (`exit 1`); never silently ship an unsigned release when signing was partially wired.
  3. **Optional non-secret pin variable set** → refuse unsigned/ad-hoc/ephemeral fallback and verify the signed artifact's identity matches the pin.
- **Recommended GitHub Environment protection:** Once you add signing secrets to the `release-signing` environment, restrict its deployment branches/tags to `v*` tags (and `master` for dry runs) so arbitrary feature branches cannot access signing credentials.

---

## 1. Linux ABI (`glibc 2.28` floor + static `musl` qualification)

- **Default release archives (`velvet-brain-{x86_64,aarch64}-unknown-linux-gnu.tar.gz`):**
  Built inside digest-pinned PyPA `manylinux_2_28` (AlmaLinux 8, `glibc 2.28`, GCC 14) containers using SHA-256-verified `rustup-init` + `RUST_VERSION`. This covers Ubuntu 20.04/22.04/24.04 LTS, Debian 10/11/12/13, RHEL/Alma/Rocky 8/9, Raspberry Pi OS Bullseye/Bookworm, and modern glibc NAS hosts while keeping the exact archive filenames expected by `getvelvet.tv/install.sh` and `velvet-brain update`.
- **Automated ELF ABI gate:**
  Every Linux release build runs [`packaging/check-elf-abi.py`](../packaging/check-elf-abi.py) (`--max-glibc 2.28`) to verify ELF64 executable type, architecture, standard GNU interpreter, base-system `DT_NEEDED` allowlist, zero C++ runtime symbols (`GLIBCXX_*`/`CXXABI_*`), zero build-dir `RPATH`/`RUNPATH`, zero `GLIBC_PRIVATE`/`GLIBC_ABI_DT_RELR`, and max `GLIBC_* <= 2.28`. The Linux smoke test also unsets `LD_LIBRARY_PATH` so build-image libraries cannot mask missing runtime dependencies.
- **Static `musl` qualification (`verify_musl=true`):**
  Wasmtime 51 lists `*-unknown-linux-musl` as Tier 3. To qualify fully static musl builds (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`) on real Alpine Linux before promoting them to default release assets, dispatch `Release` with `verify_musl=true`. The `brain-musl` job compiles with `+crt-static`, enforces `0 PT_INTERP` / `0 DT_NEEDED` via `packaging/check-elf-abi.py --static-musl`, and boots the binary inside a digest-pinned `alpine:3.21` container to verify `/health`, Goose C ranking, and all shipped Wasm plugins.

---

## 2. macOS Developer ID Signing & Notarization (`sign-macos`)

Before `brain-macos` uploads either binary, its Mach-O ABI step requires system dylibs only (`/usr/lib/`, `/System/Library/`), no `LC_RPATH`, and a minimum macOS version of 11.0 or older. The release Mac has Homebrew, so a binary linked against it would still pass the smoke test there.

Configure these secrets and optional variable in the **`release-signing`** GitHub Environment (or repository settings):

| Name | Type | Description |
| --- | --- | --- |
| `APPLE_CERT_P12_BASE64` | Secret | Base64-encoded Developer ID Application `.p12` (`base64 -w0 cert.p12`) |
| `APPLE_CERT_P12_PASSWORD` | Secret | Export password for the `.p12` |
| `APPLE_NOTARY_KEY_BASE64` | Secret | Base64-encoded App Store Connect API key (`AuthKey_XXXXXXXXXX.p8`) |
| `APPLE_NOTARY_KEY_ID` | Secret | App Store Connect API Key ID |
| `APPLE_NOTARY_ISSUER_ID` | Secret | App Store Connect Issuer UUID |
| `APPLE_TEAM_ID` | Variable (optional pin) | 10-char uppercase Apple Team ID (`^[A-Z0-9]{10}$`). When set, ad-hoc fallback is refused and `TeamIdentifier` must match. |

> **OpenSSL 3 export gotcha:** If exporting a `.p12` with OpenSSL 3 on Linux, pass `-legacy` (`openssl pkcs12 -export -legacy ...`) or export directly from macOS Keychain Access so macOS `security import` does not reject modern PBES2/AES-256 MACs.

### Hardened Runtime & Wasmtime Entitlements

- Both Developer ID and ad-hoc builds sign with `--options runtime --entitlements packaging/macos/entitlements.plist --identifier tv.getvelvet.brain` **before** the smoke test so every dry run exercises the exact Hardened Runtime profile with Wasmtime 51.
- [`packaging/macos/entitlements.plist`](../packaging/macos/entitlements.plist) grants **only** `com.apple.security.cs.allow-unsigned-executable-memory` (Wasmtime 51 transitions private pages via `mprotect(PROT_READ|PROT_EXEC)` without `MAP_JIT`).
- Bare Mach-O binaries inside `.tar.gz` cannot be `stapler staple`d; Gatekeeper fetches the accepted notarization ticket online on first quarantined launch.

---

## 3. Windows Authenticode Signing (`sign-windows`)

Two mutually exclusive backends are supported inside the **`release-signing`** GitHub Environment; configuring both fails the job.

### Option A: Azure Artifact Signing (Recommended — CA/B Forum HSM-compliant)

Since June 2023, publicly trusted OV/EV code-signing keys must reside on hardware (HSMs), so newly issued public certs are not available as exportable `.pfx` files. Azure Artifact Signing (formerly Trusted Signing) signs via short-lived certificates and GitHub OIDC federation with zero long-lived private keys.

**Entra ID Federated Credential configuration:**

- **Issuer:** `https://token.actions.githubusercontent.com`
- **Subject identifier:** `repo:getvelvet/velvet:environment:release-signing`
- **Audience:** `api://AzureADTokenExchange`

| Name | Type | Description |
| --- | --- | --- |
| `AZURE_CLIENT_ID` | Secret | Entra ID application (client) ID with Artifact Signing Certificate Profile Signer role |
| `AZURE_TENANT_ID` | Secret | Entra ID tenant ID |
| `ARTIFACT_SIGNING_ENDPOINT` | Variable | Regional endpoint (e.g. `https://eus.codesigning.azure.net`) |
| `ARTIFACT_SIGNING_ACCOUNT` | Variable | Artifact Signing account name |
| `ARTIFACT_SIGNING_PROFILE` | Variable | Certificate profile name |
| `WINDOWS_SIGNER_SUBJECT` | Variable (optional pin) | Exact expected `SignerCertificate.Subject` string; refuses unsigned fallback when set |
| `WINDOWS_TIMESTAMP_URL` | Variable (optional) | RFC 3161 TSA override (defaults to `http://timestamp.acs.microsoft.com`) |

The job requests a GitHub OIDC token scoped to `release-signing`, authenticates via `az login --federated-token`, downloads the version- and SHA-256-pinned `Microsoft.Trusted.Signing.Client` NuGet package, extracts `Azure.CodeSigning.Dlib.dll` via `[System.IO.Compression.ZipFile]::ExtractToDirectory`, pins credential resolution strictly to `AzureCliCredential`, signs both `velvet-brain.exe` and `velvet-brainw.exe` via `signtool /dlib`, and verifies both with `signtool verify /pa /v` + `Get-AuthenticodeSignature`.

### Option B: Existing Publicly Trusted PFX

Supported if you already hold a valid, publicly trusted code-signing `.pfx` chaining to Windows' default trusted root store (self-signed / private-CA certificates will intentionally fail `signtool verify /pa` and `Get-AuthenticodeSignature`).

| Name | Type | Description |
| --- | --- | --- |
| `WINDOWS_CERT_BASE64` | Secret | Base64-encoded `.pfx` with Code Signing EKU (`1.3.6.1.5.5.7.3.3`) |
| `WINDOWS_CERT_PASSWORD` | Secret | PFX import password |
| `WINDOWS_SIGNER_SUBJECT` | Variable (optional pin) | Exact expected `SignerCertificate.Subject` string; refuses unsigned fallback when set |
| `WINDOWS_TIMESTAMP_URL` | Variable (optional) | RFC 3161 TSA override (defaults to `http://timestamp.digicert.com`) |

The PFX is imported into `Cert:\CurrentUser\My` via PowerShell `SecureString`, the unique private-key leaf cert is selected and checked for Code Signing EKU, `signtool.exe` signs by `/sha1 <thumbprint>` (never passing `/p` or `/f` on argv), and every imported certificate thumbprint is deleted with `-DeleteKey` in a `finally` block.

---

## 4. Android TV / Fire TV APK Signing (`apk`)

Android enforces certificate continuity for in-place upgrades: every published `tv.getvelvet` APK must be signed with the same permanent keystore, or users have to uninstall and lose app data.

Configure these **Repository Secrets** and **Repository Variable** (the `apk` job reads them directly at repository scope rather than the `release-signing` environment):

| Name | Type | Description |
| :--- | :--- | :--- |
| `ANDROID_KEYSTORE_BASE64` | Secret | Base64-encoded PKCS12/JKS release keystore (`base64 -w0 velvet-release.p12`) |
| `ANDROID_KEYSTORE_PASSWORD` | Secret | Keystore password |
| `ANDROID_KEY_ALIAS` | Secret | Key alias inside the keystore (e.g. `velvet-release`) |
| `ANDROID_KEY_PASSWORD` | Secret (optional) | Key password if different from `ANDROID_KEYSTORE_PASSWORD` |
| `ANDROID_RELEASE_CERT_SHA256` | Variable (required for publish) | 64-char hex SHA-256 certificate digest of the release key |

Generate the permanent keystore once offline and store the `.p12`, passwords, and fingerprint in a password manager before pushing the first public `v*` tag:

```bash
keytool -genkeypair -v \
  -keystore velvet-release.p12 -storetype PKCS12 \
  -alias velvet-release \
  -keyalg RSA -keysize 4096 -sigalg SHA256withRSA \
  -validity 10000 \
  -dname "CN=Velvet Release, O=Velvet"

# Base64 for ANDROID_KEYSTORE_BASE64:
base64 -w0 velvet-release.p12

# 64-hex SHA-256 fingerprint for ANDROID_RELEASE_CERT_SHA256:
keytool -list -v -keystore velvet-release.p12 -alias velvet-release \
  | awk '/SHA256:/ {gsub(/:/,"",$2); print tolower($2)}'
```

- **Dry runs (`workflow_dispatch` with no `tag`):** allow an ephemeral keypair when no Android secrets or pin are set.
- **Published releases (`v*` tag or `workflow_dispatch` with `tag`):** fail closed unless all required secrets and `ANDROID_RELEASE_CERT_SHA256` are set and `apksigner verify` confirms both APK Signature Scheme v2 and v3 plus the exact pinned SHA-256 digest and 16 KiB `zipalign`.

---

## 5. Package Manager Manifests (Homebrew, Scoop, WinGet)

- On every published tag, `release.yml` runs [`packaging/generate-manifests.py`](../packaging/generate-manifests.py) against the final `SHA256SUMS.txt` and uploads the `package-manifests` workflow artifact containing:
  - `homebrew/Formula/velvet.rb` (installs core plugins into persistent `var/velvet/plugins` on `post_install` so user-installed companion plugins survive `brew upgrade` and `brew cleanup`)
  - `scoop/bucket/velvet.json` (refreshes core plugins into persistent `%LOCALAPPDATA%\Velvet\plugins` on `post_install`)
  - `winget/manifests/g/getvelvet/Velvet/<version>/*.yaml` (`ManifestVersion: 1.28.0`, portable zip)
- **Homebrew tap auto-bump (`homebrew-tap` job):**
  Runs only on **stable** published releases (`prerelease == 'false'`) when `secrets.HOMEBREW_TAP_TOKEN` (a fine-grained PAT with `Contents: Read and write` scoped strictly to `getvelvet/homebrew-tap`) is configured. It runs `packaging/generate-manifests.py` from the active workflow SHA (`github.sha`) while downloading and verifying all four explicit Unix tarballs for `$TAG` against `SHA256SUMS.txt` without `--ignore-missing`, skips gracefully if a maintenance tag is older than the existing formula (`--verify-no-downgrade` with `--downgrade-exit-code 10`, separate from `argparse` exit code `2`), checks Ruby syntax (`ruby -c`), and pushes `Formula/velvet.rb` without `--force`.
- **Scoop bucket auto-bump (`scoop-bucket` job):**
  Runs only on **stable** published releases (`prerelease == 'false'`) when `secrets.SCOOP_BUCKET_TOKEN` (a fine-grained PAT with `Contents: Read and write` scoped strictly to `getvelvet/scoop-bucket`) is configured. It runs `packaging/generate-manifests.py` from the active workflow SHA (`github.sha`) while downloading and verifying `velvet-brain-x86_64-pc-windows-msvc.zip` for `$TAG` strictly against `SHA256SUMS.txt`, skips gracefully if a maintenance tag is older than the existing manifest (`--verify-no-downgrade` with `--downgrade-exit-code 10`, separate from `argparse` exit code `2`), validates the JSON output, and pushes `bucket/velvet.json` without `--force`.
  > **Private repo note:** Keep `HOMEBREW_TAP_TOKEN` and `SCOOP_BUCKET_TOKEN` unset while `getvelvet/velvet` is private; Homebrew, Scoop, and WinGet users require anonymously downloadable release assets.
