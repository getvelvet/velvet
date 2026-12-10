// The script served at /install.ps1. It is the Windows twin of install-sh.ts:
// the same release assets, strict single-entry SHA-256 verification before
// unpacking, archive traversal preflight, and zero-UAC per-user installation.

import { PROVIDER_PACK_URL, type Repo } from "./env.ts";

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
# To install from a mirror of the release assets, set $env:VELVET_RELEASE_BASE to its https:// URL.

& {
  $ErrorActionPreference = 'Stop'
  $ProgressPreference = 'SilentlyContinue'

  $repoUrl = 'https://github.com/${repo.owner}/${repo.name}'
  $base = if ($env:VELVET_RELEASE_BASE) { $env:VELVET_RELEASE_BASE.TrimEnd('/') } else { 'https://github.com/${repo.owner}/${repo.name}/releases/latest/download' }
  $baseUri = $null
  if (-not [Uri]::TryCreate($base, [UriKind]::Absolute, [ref]$baseUri)) {
    throw "velvet: VELVET_RELEASE_BASE is not a valid URL ($base). Nothing was installed."
  }
  # Local files skip TLS, so a test run has to ask for them by name.
  if ($baseUri.IsFile) {
    if ($env:VELVET_UNSAFE_ALLOW_FILE_MIRROR -ne '1') {
      throw "velvet: refusing a file:// VELVET_RELEASE_BASE ($base); use an https:// URL. Nothing was installed."
    }
    Write-Host 'velvet: warning: installing from a local file mirror (VELVET_UNSAFE_ALLOW_FILE_MIRROR=1).'
  } elseif ($baseUri.Scheme -ne 'https') {
    throw "velvet: refusing non-HTTPS download URL ($base). Nothing was installed."
  }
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

    function Download-HttpsFile {
      param([string]$UriString, [string]$DestPath)
      $current = [Uri]$UriString
      for ($hop = 0; $hop -le 5; $hop++) {
        if ($current.Scheme -ne 'https') {
          throw "velvet: refusing non-HTTPS download URL ($($current.AbsoluteUri)). Nothing was installed."
        }
        $req = [System.Net.HttpWebRequest]::Create($current)
        $req.AllowAutoRedirect = $false
        $req.Timeout = 300000
        $req.ReadWriteTimeout = 300000
        $req.UserAgent = 'velvet-installer'
        $resp = $null
        try {
          $resp = [System.Net.HttpWebResponse]$req.GetResponse()
        } catch [System.Net.WebException] {
          if ($_.Exception.Response) {
            $resp = [System.Net.HttpWebResponse]$_.Exception.Response
          } else {
            throw
          }
        }
        try {
          $code = [int]$resp.StatusCode
          if ($code -in @(301, 302, 303, 307, 308)) {
            $loc = $resp.Headers['Location']
            if ([string]::IsNullOrWhiteSpace($loc)) {
              throw "velvet: redirect missing Location header ($($current.AbsoluteUri)). Nothing was installed."
            }
            $nextUri = $null
            if (-not [Uri]::TryCreate($current, $loc, [ref]$nextUri) -or $nextUri.Scheme -ne 'https') {
              throw "velvet: refusing non-HTTPS redirect ($loc). Nothing was installed."
            }
            $current = $nextUri
            continue
          }
          if ($code -ne 200) {
            throw "velvet: download failed with HTTP $code ($($current.AbsoluteUri)). Nothing was installed."
          }
          $inStream = $resp.GetResponseStream()
          $outStream = [IO.File]::Create($DestPath)
          try {
            $inStream.CopyTo($outStream)
          } finally {
            $outStream.Dispose()
            $inStream.Dispose()
          }
          return
        } finally {
          if ($resp) { $resp.Dispose() }
        }
      }
      throw "velvet: too many redirects while downloading $UriString. Nothing was installed."
    }

    foreach ($name in @($zipName, 'SHA256SUMS.txt')) {
      $source = "$base/$name"
      $dest = Join-Path $tmp $name
      if ($baseUri.IsFile) {
        Copy-Item -LiteralPath ([Uri]$source).LocalPath -Destination $dest
      } else {
        Download-HttpsFile -UriString $source -DestPath $dest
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

    # Preflight-validate extracted payload and run --version on the staged binary before touching live files.
    $stagedBrain = Join-Path $pkg 'velvet-brain.exe'
    $pkgPlugins = Join-Path $pkg 'plugins'
    $stagedPlugins = if (Test-Path -LiteralPath $pkgPlugins) {
      @(Get-ChildItem -LiteralPath $pkgPlugins -Filter '*.component.wasm' -File)
    } else {
      @()
    }
    if (-not (Test-Path -LiteralPath $stagedBrain)) {
      throw 'velvet: extracted archive is missing velvet-brain.exe. Nothing was installed.'
    }
    if ($stagedPlugins.Count -eq 0) {
      throw 'velvet: extracted archive is missing bundled plugins. Nothing was installed.'
    }
    if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
      $versionOk = $false
      try {
        $global:LASTEXITCODE = 0
        & $stagedBrain --version *> $null
        if ($LASTEXITCODE -eq 0) { $versionOk = $true }
      } catch {
        $versionOk = $false
      }
      if (-not $versionOk) {
        throw 'velvet: downloaded binary failed its --version check. Nothing was installed.'
      }
    }

    New-Item -ItemType Directory -Force -Path $bin, $plugins, $configDir | Out-Null

    # Stage replacements and keep backups across executables, alias, plugins, and example config.
    # A running brain keeps its .exe locked against overwriting, but Windows allows renaming it.
    # Nothing is pruned until the entire swap succeeds; any error restores every prior file.
    $txId = [guid]::NewGuid().ToString('N').Substring(0, 8)
    $backups = New-Object System.Collections.ArrayList
    $stagedFiles = New-Object System.Collections.ArrayList
    $swapFile = {
      param([string]$from, [string]$to, [bool]$useHardLink)
      $stagePath = "$to.new.$txId"
      $bakPath = "$to.old.$txId"
      [void]$stagedFiles.Add($stagePath)
      if ($useHardLink) {
        try { New-Item -ItemType HardLink -Path $stagePath -Target $from | Out-Null }
        catch { Copy-Item -LiteralPath $from -Destination $stagePath -Force }
      } else {
        Copy-Item -LiteralPath $from -Destination $stagePath -Force
      }
      $hadOriginal = Test-Path -LiteralPath $to
      if ($hadOriginal) {
        Remove-Item -LiteralPath $bakPath -Force -ErrorAction SilentlyContinue
        Move-Item -LiteralPath $to -Destination $bakPath -Force
      }
      [void]$backups.Add(@{ Target = $to; Backup = $bakPath; HadOriginal = $hadOriginal })
      Move-Item -LiteralPath $stagePath -Destination $to -Force
    }

    try {
      foreach ($exe in @('velvet-brain.exe', 'velvet-brainw.exe')) {
        $from = Join-Path $pkg $exe
        if (-not (Test-Path -LiteralPath $from)) { continue }
        $to = Join-Path $bin $exe
        try { & $swapFile $from $to $false }
        catch {
          throw "velvet: could not replace $to. Stop Velvet (velvet-brain service uninstall, or close it) and run the installer again."
        }
      }

      # velvet.exe is the short alias. Hard links need no privilege; copy is the fallback.
      $alias = Join-Path $bin 'velvet.exe'
      try { & $swapFile (Join-Path $bin 'velvet-brain.exe') $alias $true }
      catch {
        throw "velvet: could not create alias $alias."
      }

      foreach ($plugin in $stagedPlugins) {
        & $swapFile $plugin.FullName (Join-Path $plugins $plugin.Name) $false
      }
      $exampleToml = Join-Path $pkg 'velvet.example.toml'
      if (Test-Path -LiteralPath $exampleToml) {
        & $swapFile $exampleToml (Join-Path $root 'velvet.example.toml') $false
      }
    }
    catch {
      $err = $_
      foreach ($s in $stagedFiles) {
        Remove-Item -LiteralPath $s -Force -ErrorAction SilentlyContinue
      }
      for ($i = $backups.Count - 1; $i -ge 0; $i--) {
        $entry = $backups[$i]
        Remove-Item -LiteralPath $entry.Target -Force -ErrorAction SilentlyContinue
        if ($entry.HadOriginal -and (Test-Path -LiteralPath $entry.Backup)) {
          try { Move-Item -LiteralPath $entry.Backup -Destination $entry.Target -Force } catch { }
        }
      }
      throw $err
    }

    foreach ($entry in $backups) {
      if ($entry.HadOriginal) {
        Remove-Item -LiteralPath $entry.Backup -Force -ErrorAction SilentlyContinue
      }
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

  # A registered background task keeps running the old binary until it is restarted.
  if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {
    $taskFound = $false
    try {
      $taskFound = & {
        $ErrorActionPreference = 'Continue'
        & schtasks.exe /Query /TN '\\Velvet\\VelvetBrain' *> $null
        $LASTEXITCODE -eq 0
      }
    } catch {
      $taskFound = $false
    }
    $global:LASTEXITCODE = 0
    if ($taskFound) {
      Write-Host ''
      Write-Host 'velvet: existing Task Scheduler service detected. Restart it to load the new binary:'
      Write-Host '  velvet-brain service restart'
    }
  }

  Write-Host @'

Next steps:

  velvet-brain setup

That one command writes the config, keeps the brain running each time you sign in, and prints a
private link (and QR code) for adding your provider keys from a phone or laptop.
AI agents: velvet-brain setup --non-interactive --json

Optional companion stream and debrid plugins, once setup is done:

  velvet-brain plugin install ${PROVIDER_PACK_URL}

Full guide: https://getvelvet.tv/llms.txt
'@
  Write-Host "CLI reference: $repoUrl/blob/master/docs/AGENT-SETUP.md"
}
`;
}
