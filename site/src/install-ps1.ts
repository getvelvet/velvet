// The script served at /install.ps1. It is the Windows twin of install-sh.ts:
// the same release assets, strict single-entry SHA-256 verification before
// unpacking, archive traversal preflight, and zero-UAC per-user installation.

import type { Repo } from "./env.ts";

export function installPs1(repo: Repo): string {
  return `# Velvet brain installer for Windows.
#
#   irm https://getvelvet.tv/install.ps1 | iex
#
# What it does, and nothing else:
#   1. Checks that this is Windows on x64, the only prebuilt Windows target.
#   2. Downloads velvet-brain-x86_64-pc-windows-msvc.zip and SHA256SUMS.txt from the latest GitHub release.
#   3. Verifies the zip's SHA-256 against SHA256SUMS.txt and stops if it does not match.
#   4. Validates archive entries against path traversal, then installs velvet-brain.exe (with
#      the windowless velvet-brainw.exe and a velvet.exe alias) into %LOCALAPPDATA%\\Velvet\\bin,
#      the bundled core plugins (TMDb, Trakt, AniList) into %LOCALAPPDATA%\\Velvet\\plugins,
#      and adds the bin folder to your user PATH.
# It never asks for administrator rights, never starts a service, and never asks for a key.
# To install from a mirror of the release assets, set $env:VELVET_RELEASE_BASE to its URL.

& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'

  $repoUrl = 'https://github.com/${repo.owner}/${repo.name}'
  $base = if ($env:VELVET_RELEASE_BASE) { $env:VELVET_RELEASE_BASE.TrimEnd('/') } else { 'https://github.com/${repo.owner}/${repo.name}/releases/latest/download' }
  $target = 'x86_64-pc-windows-msvc'
  $pkgName = "velvet-brain-$target"
  $zipName = "$pkgName.zip"

  if ($env:OS -ne 'Windows_NT') {
    throw 'velvet: this installer is for Windows. On Linux or macOS run: curl -fsSL https://getvelvet.tv/install.sh | bash'
  }
  $arch = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
    $env:PROCESSOR_ARCHITEW6432.Trim()
  } elseif (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITECTURE)) {
    $env:PROCESSOR_ARCHITECTURE.Trim()
  } else {
    try {
      switch ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
        'X64' { 'AMD64' }
        'Arm64' { 'ARM64' }
        default { [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString() }
      }
    } catch { '' }
  }
  if ($arch -ne 'AMD64') {
    throw "velvet: no prebuilt binary for Windows $arch. Use Docker or build from source: $repoUrl"
  }
  if ($PSVersionTable.PSVersion.Major -lt 5) {
    throw 'velvet: PowerShell 5.1 or newer is required.'
  }
  if (-not $env:LOCALAPPDATA -or -not $env:APPDATA) {
    throw 'velvet: LOCALAPPDATA and APPDATA must be set. Nothing was installed.'
  }

  $root = Join-Path $env:LOCALAPPDATA 'Velvet'
  $bin = Join-Path $root 'bin'
  $plugins = Join-Path $root 'plugins'
  $configDir = Join-Path $env:APPDATA 'Velvet'

  $prevTls = [Net.ServicePointManager]::SecurityProtocol
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ('velvet-install-' + [guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    [Net.ServicePointManager]::SecurityProtocol = $prevTls -bor [Net.SecurityProtocolType]::Tls12

    foreach ($name in @($zipName, 'SHA256SUMS.txt')) {
      $source = "$base/$name"
      $dest = Join-Path $tmp $name
      $uri = [Uri]$source
      if ($uri.IsFile) {
        Copy-Item -LiteralPath $uri.LocalPath -Destination $dest
      } else {
        if ($uri.Scheme -ne 'https') {
          throw "velvet: refusing non-HTTPS download URL ($source). Nothing was installed."
        }
        Invoke-WebRequest -Uri $source -OutFile $dest -UseBasicParsing
      }
      if ($name -eq $zipName) { Write-Host "velvet: downloaded $zipName" }
    }
    $zip = Join-Path $tmp $zipName

    # Exactly one checksum line must name this zip. Anything else is treated as tampering.
    $pattern = '^([0-9a-fA-F]{64})\\s+\\*?' + [regex]::Escape($zipName) + '$'
    $entries = @(Get-Content -LiteralPath (Join-Path $tmp 'SHA256SUMS.txt') | ForEach-Object { if ($_ -match $pattern) { $Matches[1] } })
    if ($entries.Count -ne 1) {
      throw "velvet: SHA256SUMS.txt has no single entry for $zipName. Nothing was installed."
    }

    Write-Host 'velvet: verifying SHA-256'
    $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    if ($actual.ToLowerInvariant() -ne $entries[0].ToLowerInvariant()) {
      throw "velvet: SHA-256 mismatch for $zipName. The download is corrupt or was altered. Nothing was installed."
    }

    # Preflight every archive entry before unpacking to prevent Zip Slip, ADS, and zip bombs.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
    try {
      [int64]$totalBytes = 0
      $maxBytes = 256MB
      $reserved = '^(CON|PRN|AUX|NUL|COM[0-9]|LPT[0-9])(\\..+)?$'
      $hasBinary = $false
      foreach ($entry in $archive.Entries) {
        $norm = $entry.FullName.Replace('\\', '/')
        if ($norm.StartsWith('/') -or $norm.Contains(':') -or -not $norm.StartsWith("$pkgName/")) {
          throw "velvet: unexpected archive entry ($($entry.FullName)). Nothing was installed."
        }
        foreach ($seg in ($norm.Split('/') | Where-Object { $_ -ne '' })) {
          if ($seg -eq '.' -or $seg -eq '..' -or $seg.EndsWith('.') -or $seg.EndsWith(' ') -or ($seg -imatch $reserved)) {
            throw "velvet: unsafe archive path segment ($($entry.FullName)). Nothing was installed."
          }
        }
        $totalBytes += $entry.Length
        if ($totalBytes -gt $maxBytes) {
          throw 'velvet: archive exceeds expected maximum size. Nothing was installed.'
        }
        if ($norm -ieq "$pkgName/velvet-brain.exe") {
          $hasBinary = $true
        }
      }
      if (-not $hasBinary) {
        throw "velvet: archive does not contain $pkgName/velvet-brain.exe. Nothing was installed."
      }
    }
    finally {
      $archive.Dispose()
    }

    Expand-Archive -LiteralPath $zip -DestinationPath $tmp
    $pkg = Join-Path $tmp $pkgName
    New-Item -ItemType Directory -Force -Path $bin, $plugins, $configDir | Out-Null

    # A running brain keeps its .exe locked against overwriting, but Windows allows renaming it.
    # Move the old binary aside so upgrades work without stopping the brain first.
    $aside = {
      param($path)
      if (Test-Path -LiteralPath $path) {
        Remove-Item -LiteralPath "$path.old" -Force -ErrorAction SilentlyContinue
        try { Move-Item -LiteralPath $path -Destination "$path.old" -Force } catch { }
      }
    }
    foreach ($exe in @('velvet-brain.exe', 'velvet-brainw.exe')) {
      $from = Join-Path $pkg $exe
      if (-not (Test-Path -LiteralPath $from)) { continue }
      $to = Join-Path $bin $exe
      & $aside $to
      try { Copy-Item -LiteralPath $from -Destination $to -Force }
      catch {
        if ((Test-Path -LiteralPath "$to.old") -and -not (Test-Path -LiteralPath $to)) {
          try { Move-Item -LiteralPath "$to.old" -Destination $to -Force } catch { }
        }
        throw "velvet: could not replace $to. Stop Velvet (velvet-brain service uninstall, or close it) and run the installer again."
      }
      Remove-Item -LiteralPath "$to.old" -Force -ErrorAction SilentlyContinue
    }

    # velvet.exe is the short alias. Hard links need no privilege; copy is the fallback.
    $alias = Join-Path $bin 'velvet.exe'
    & $aside $alias
    try { New-Item -ItemType HardLink -Path $alias -Target (Join-Path $bin 'velvet-brain.exe') | Out-Null }
    catch {
      try { Copy-Item -LiteralPath (Join-Path $bin 'velvet-brain.exe') -Destination $alias -Force }
      catch {
        if ((Test-Path -LiteralPath "$alias.old") -and -not (Test-Path -LiteralPath $alias)) {
          try { Move-Item -LiteralPath "$alias.old" -Destination $alias -Force } catch { }
        }
        throw "velvet: could not create alias $alias."
      }
    }
    Remove-Item -LiteralPath "$alias.old" -Force -ErrorAction SilentlyContinue

    $pkgPlugins = Join-Path $pkg 'plugins'
    if (Test-Path -LiteralPath $pkgPlugins) {
      Get-ChildItem -LiteralPath $pkgPlugins -Filter '*.component.wasm' -File | ForEach-Object {
        Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $plugins $_.Name) -Force
      }
    }
    $exampleToml = Join-Path $pkg 'velvet.example.toml'
    if (Test-Path -LiteralPath $exampleToml) {
      Copy-Item -LiteralPath $exampleToml -Destination (Join-Path $root 'velvet.example.toml') -Force
    }
  }
  finally {
    [Net.ServicePointManager]::SecurityProtocol = $prevTls
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
  }

  # Add the bin folder to the user PATH once, preserving REG_EXPAND_SZ and long PATH values,
  # then make it available immediately in this terminal too.
  if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
    $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
      $raw = [string]$envKey.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
      $parts = @($raw -split ';' | Where-Object { $_ })
      $present = @($parts | Where-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\\') -ieq $bin })
      if ($present.Count -eq 0) {
        $kind = if ($raw) { $envKey.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        $envKey.SetValue('Path', (($parts + $bin) -join ';'), $kind)
        $poke = 'VELVET_PATH_REFRESH_' + [guid]::NewGuid().ToString('N')
        [Environment]::SetEnvironmentVariable($poke, '1', 'User')
        [Environment]::SetEnvironmentVariable($poke, $null, 'User')
      }
    }
    finally {
      $envKey.Close()
    }
  }
  $sep = [IO.Path]::PathSeparator
  if (@($env:Path -split $sep | Where-Object { $_.TrimEnd('\\') -ieq $bin }).Count -eq 0) {
    $env:Path = "$env:Path$sep$bin"
  }

  Write-Host ''
  Write-Host "velvet: installed velvet-brain to $bin (checksum verified)."
  Write-Host 'velvet: the folder is on your user PATH. velvet-brain works in this terminal and in new ones.'
  if (-not (Get-Command ffmpeg -CommandType Application -ErrorAction SilentlyContinue)) {
    Write-Host 'velvet: ffmpeg was not found. Watching on a phone or in a browser needs it:'
    Write-Host '  winget install Gyan.FFmpeg'
  }
  Write-Host @'

Next steps:

  velvet-brain init
  velvet-brain service install
  velvet-brain doctor
  velvet-brain setup-url

init writes the config, service install keeps the brain running each time you sign in,
doctor shows what is still missing, and setup-url prints a private link for adding your
provider keys from a phone or laptop.
'@
  Write-Host "Full guide: $repoUrl/blob/master/docs/AGENT-SETUP.md"
}
`;
}
