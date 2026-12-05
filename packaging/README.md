# Velvet Packaging & Distribution

Deterministic package-manager manifest generators, Linux ELF ABI gates, and macOS Hardened Runtime entitlements used by [`.github/workflows/release.yml`](../.github/workflows/release.yml).

## Contents

- [`generate-manifests.py`](generate-manifests.py) — Stdlib-only Python generator that reads a release tag (`vMAJOR.MINOR.PATCH[-pre]`) and release-level `SHA256SUMS.txt` and emits:
  - **Homebrew formula** (`homebrew/Formula/velvet.rb`) for macOS (`arm64` / `x86_64`) and Linux (`arm64` / `x86_64`), refreshing bundled core Wasm plugins into persistent `var/velvet/plugins` (preserving user-installed companion plugins across `brew upgrade`) and providing a `brew services start velvet` definition.
  - **Scoop manifest** (`scoop/bucket/velvet.json`) for Windows `x64`, exposing `velvet-brain.exe`, `velvet-brainw.exe`, and the `velvet` alias, and refreshing core plugins into persistent `%LOCALAPPDATA%\Velvet\plugins` on `post_install`.
  - **WinGet v1.6 multi-file manifests** (`winget/manifests/0/0xBreadguy/Velvet/<version>/`) using `InstallerType: zip` + `NestedInstallerType: portable`.
- [`check-elf-abi.py`](check-elf-abi.py) — ELF64 architecture, interpreter, `GLIBC_*` ceiling (`2.28`), `RPATH`/`RUNPATH`, and static-`musl` verifier run on Linux release binaries.
- [`macos/entitlements.plist`](macos/entitlements.plist) — Minimal Hardened Runtime entitlements required by Wasmtime 51 (`com.apple.security.cs.allow-unsigned-executable-memory` only).
- [`tests/test_packaging.py`](tests/test_packaging.py) — Offline unit test suite (including `ruby -c`, JSON, and PyYAML schema checks).

## Usage

Generate all manifests locally from a release `SHA256SUMS.txt`:

```bash
python3 packaging/generate-manifests.py \
  --tag v0.2.0 \
  --checksums dist/SHA256SUMS.txt \
  --out dist-manifests \
  --release-date 2026-12-04
```

Verify a Linux ELF binary against the `glibc 2.28` floor (or static `musl`):

```bash
python3 packaging/check-elf-abi.py --target x86_64-unknown-linux-gnu --max-glibc 2.28 target/x86_64-unknown-linux-gnu/release/velvet-brain
python3 packaging/check-elf-abi.py --target x86_64-unknown-linux-musl --static-musl target/x86_64-unknown-linux-musl/release/velvet-brain
```

Run the unit test suite:

```bash
python3 -m unittest discover -s packaging/tests -v
```

## Publishing Notes

- **Homebrew tap (`0xBreadguy/homebrew-tap`):** Automated on stable tags when `secrets.HOMEBREW_TAP_TOKEN` is configured in GitHub repository settings (and once both `0xBreadguy/velvet` and `0xBreadguy/homebrew-tap` are public so `brew install` can fetch release assets anonymously).
- **Scoop & WinGet:** Each release run uploads the generated `package-manifests` artifact ready to commit to a Scoop bucket or submit to `microsoft/winget-pkgs` (once release assets are publicly downloadable).
- **Code signing & notarization:** See [`docs/RELEASE-SIGNING.md`](../docs/RELEASE-SIGNING.md) for Apple Developer ID, App Store Connect API notarization, and Windows Authenticode (Azure Artifact Signing or PFX) secret setup.
