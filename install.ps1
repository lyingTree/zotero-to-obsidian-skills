#Requires -Version 5.1
<#
  All-in-one installer for the 12 literature-* skills, precompiled Rust runtime/z2o.exe,
  and bundled PP-OCRv6 OCR/layout/table runtime (when included in the release bundle)
  from CNB or GitHub Releases.
  No local compilation and no first-run OCR download prompts required.

  Usage:
    ./install.ps1 [-SkillsRoot <dir>] [-Version <tag>] [-Repo <owner/repo>]
#>
param(
  [string]$SkillsRoot = "",
  [string]$Version = "",
  [string]$Repo = "lyingTree/zotero-to-obsidian-skills",
  # Legacy options retained for existing installer callers.
  [string]$ObsidianSkillsRef = "",
  [string]$ZoteroSkillsRef = "",
  [switch]$SkipExternalDependencies
)
$ErrorActionPreference = "Stop"

if (-not $SkillsRoot) {
  if ($env:Z2O_SKILLS_ROOT) {
    $SkillsRoot = $env:Z2O_SKILLS_ROOT
  } elseif (Test-Path (Join-Path $PSScriptRoot "rust\Cargo.toml")) {
    throw "Refusing to install into the source repository root ($PSScriptRoot). Pass -SkillsRoot <dir> or set Z2O_SKILLS_ROOT."
  } else {
    $SkillsRoot = $PSScriptRoot
  }
}

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToUpperInvariant()
switch ($arch) {
  "X64"   { $target = "x86_64-pc-windows-msvc" }
  "ARM64" { $target = "aarch64-pc-windows-msvc" }
  default { throw "Unsupported Windows architecture: $arch (supported: X64, ARM64)" }
}

$releaseRoot = "https://github.com/$Repo/releases"
if ($Repo -eq 'lyingTree/zotero-to-obsidian-skills') {
  $region = $env:Z2O_NETWORK_REGION
  if (-not $region -and (Get-Command curl.exe -ErrorAction SilentlyContinue)) {
    $trace = & curl.exe --disable --noproxy '*' -fsS --connect-timeout 2 --max-time 3 'https://www.cloudflare.com/cdn-cgi/trace' 2>$null
    $location = @($trace) | Where-Object { $_ -cmatch '^loc=[A-Z]{2}$' } | Select-Object -First 1
    if ($location) { $region = $location.Substring(4) }
  }
  if ($region -eq 'CN') { $releaseRoot = "https://cnb.cool/$Repo/-/releases" }
}

if (-not $Version) {
  $versionFile = Join-Path $PSScriptRoot "VERSION"
  if (Test-Path $versionFile) {
    $Version = (Get-Content $versionFile -Raw).Trim()
  }
}
if ($Version -and -not $Version.StartsWith("v")) {
  $Version = "v$Version"
}
if (-not $Version) {
  if ($releaseRoot.StartsWith('https://cnb.cool/')) {
    $latestUrl = & curl.exe --disable --noproxy '*' -fsSI --connect-timeout 10 --max-time 20 --output NUL --write-out '%{redirect_url}' "https://cnb.cool/$Repo/-/badge/release.link"
    if ($LASTEXITCODE -eq 0 -and $latestUrl -cmatch "^$([regex]::Escape($releaseRoot))/tag/(v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)$") {
      $Version = $Matches[1]
    }
  } else {
    $releaseInfo = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers @{ "User-Agent" = "z2o-installer" }
    $Version = $releaseInfo.tag_name
  }
}
if (-not $Version) {
  throw "Could not determine release version tag from $releaseRoot."
}

$archiveName = "z2o-skills-$target.zip"
$baseUrl = "$releaseRoot/download/$Version"
$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("z2o-install-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null

function Get-FileSha256Hex([string]$path) {
  return (Get-FileHash -Path $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

try {
  $archivePath = Join-Path $tmpRoot $archiveName
  $sumsPath = Join-Path $tmpRoot "SHA256SUMS.txt"

  Write-Host "==> Downloading $archiveName and SHA256SUMS.txt from $baseUrl ..."
  Invoke-WebRequest -Uri "$baseUrl/$archiveName" -OutFile $archivePath -UseBasicParsing
  Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing

  $expectedSha = $null
  foreach ($line in (Get-Content $sumsPath)) {
    $trimmed = $line.Trim()
    if ($trimmed -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($archiveName))$") {
      $expectedSha = $Matches[1].ToLowerInvariant()
      break
    }
  }
  if (-not $expectedSha) {
    throw "Archive $archiveName not found in SHA256SUMS.txt"
  }
  $actualSha = Get-FileSha256Hex $archivePath
  if ($actualSha -ne $expectedSha) {
    throw "SHA-256 mismatch for $archiveName (expected $expectedSha, got $actualSha)"
  }

  $extractDir = Join-Path $tmpRoot "bundle"
  Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

  $manifestPath = Join-Path $extractDir "package.json"
  if (-not (Test-Path $manifestPath)) {
    throw "Bundle is missing package.json"
  }
  $manifestSha = Get-FileSha256Hex $manifestPath
  # The packaged executable lives inside the extracted bundle; the installer runs it
  # from this temporary staging area. `z2o install` publishes it into ~/.z2o/runtime,
  # so the skills tree never keeps a runtime subtree.
  $z2oExe = Join-Path $extractDir "skills\literature-zotero2obsidian\staged\z2o.exe"
  if (-not (Test-Path $z2oExe)) {
    throw "Bundle is missing its staged z2o.exe"
  }

  if (-not (Test-Path $SkillsRoot)) {
    New-Item -ItemType Directory -Path $SkillsRoot -Force | Out-Null
  }
  $resolvedSkillsRoot = (Resolve-Path $SkillsRoot).Path

  # Migrate a profile from a previously installed skill tree before the new
  # files replace it; `z2o install` also publishes the runtime to ~/.z2o first.
  # A legacy profile must not be silently dropped: a failed migration aborts
  # the install so the old tree stays intact and the user can retry.
  $previousSkill = Join-Path $resolvedSkillsRoot "literature-zotero2obsidian"
  if (Test-Path (Join-Path $previousSkill "user\profile.json")) {
    & $z2oExe migrate-legacy $previousSkill | Out-Null
    if ($LASTEXITCODE -ne 0) {
      throw "Cannot migrate the legacy profile from $previousSkill\user\profile.json"
    }
  }

  Write-Host "==> Installing 12 literature-* skills into $resolvedSkillsRoot (runtime published to ~/.z2o/runtime) ..."
  $installOutput = & $z2oExe install $manifestPath $manifestSha $resolvedSkillsRoot
  if ($LASTEXITCODE -ne 0) {
    throw "z2o install failed with exit code $LASTEXITCODE"
  }
  Write-Host $installOutput

  # Verify with the staged executable; the runtime now lives under ~/.z2o, not the skill tree.
  $verifyOutput = & $z2oExe verify-install $manifestPath $manifestSha $resolvedSkillsRoot
  if ($LASTEXITCODE -ne 0) {
    throw "z2o verify-install failed with exit code $LASTEXITCODE"
  }
  Write-Host $verifyOutput

  Write-Host "==> Rust skill installation complete ($Version, $target)."
}
finally {
  Remove-Item $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
}
