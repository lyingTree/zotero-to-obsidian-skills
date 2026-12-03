#Requires -Version 5.1
param(
  [Parameter(Mandatory,ParameterSetName='Tag')][ValidatePattern('^v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$')][string]$Version,
  [Parameter(Mandatory,ParameterSetName='Skill')][string]$SkillFile,
  [switch]$OcrWorker,
  # Installer-internal: publish locally staged inputs instead of downloading.
  [string]$LocalAsset,
  [string]$LocalOcrDir,
  [string]$LocalExpectedSha,
  [string]$LocalOcrExpectedSha,
  # Optional: previous skill tree whose legacy user/profile.json is migrated.
  [string]$SkillRoot,
  [string[]]$Run,
  [AllowEmptyString()][string]$InputText,
  [string]$StderrFile,
  [string]$TimeoutSeconds = '120',
  [Parameter(ValueFromPipeline)][AllowNull()][object]$PipelineInput
)
begin { $requestLines = [Collections.Generic.List[string]]::new() }
process { if ($null -ne $PipelineInput) { $requestLines.Add([string]$PipelineInput) } }
end {
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
function Resolve-RequestInput {
  param($Lines, [bool]$HasText, [string]$Text)
  if ($HasText) {
    if ($Lines.Count) {
      $global:LASTEXITCODE = 1
      throw 'Cannot combine -InputText with non-null pipeline input.'
    }
    return $Text
  }
  return $Lines -join [Environment]::NewLine
}
$requestInput = Resolve-RequestInput $requestLines ($PSBoundParameters.ContainsKey('InputText')) $InputText
$homeDir = if ($env:Z2O_HOME) { $env:Z2O_HOME } elseif ($env:USERPROFILE) { $env:USERPROFILE } elseif ($env:HOME) { $env:HOME } else { throw 'Cannot resolve the user home directory for ~/.z2o' }
$homeDir = $homeDir.Replace('/', '\')
if ($homeDir -match '^\\\\\?\\unc(?:\\(.*))?$') {
  $homeDir = '\\' + $Matches[1]
} elseif ($homeDir -match '^\\\\\?\\[a-z]:[\\/]') {
  $homeDir = $homeDir.Substring(4)
} elseif ($homeDir -match '^\\\\[.?]\\') {
  throw 'Unsupported Windows device namespace; use a drive or UNC path'
}
if ($homeDir.StartsWith('\\') -and $homeDir -notmatch '^\\\\[^\\]+\\[^\\]+') {
  throw 'Incomplete UNC path; expected a server and share'
}
. (Join-Path $PSScriptRoot 'runtime-process.ps1')
$TimeoutSeconds = ConvertTo-Z2oTimeout $TimeoutSeconds
if ($SkillFile) {
  $text = [IO.File]::ReadAllText((Get-NativeIoPath ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($SkillFile))))
  $header = [regex]::Match($text, '(?s)\A---\r?\n(.*?)\r?\n---(?:\r?\n|$)')
  $tags = [regex]::Matches($header.Groups[1].Value, '(?m)^version:[ \t]*(v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)[ \t]*\r?$')
  if ($tags.Count -ne 1) { throw "Missing or invalid skill version in $SkillFile" }
  $Version = $tags[0].Groups[1].Value
}
# The skill directory only locates this script and read-only resources; nothing
# is ever written under it. All runtime state lives under ~/.z2o.
if (-not $SkillRoot) { $SkillRoot = Split-Path -Parent $PSScriptRoot }
$provider = $null
$drive = $null
$homeDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($homeDir, [ref]$provider, [ref]$drive)
if ($provider.Name -ne 'FileSystem') { throw 'Z2O_HOME must resolve to a filesystem directory' }
$homeDir = [IO.Path]::GetFullPath($homeDir)
$stateRoot = Join-Path $homeDir '.z2o'
$target = switch ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
  X64 { 'x86_64-pc-windows-msvc' }
  Arm64 { 'aarch64-pc-windows-msvc' }
  default { throw 'Unsupported Windows architecture for z2o' }
}
function Join-FilePath([string]$Base, [string]$Child) {
  [IO.Path]::Combine($Base, $Child.Replace('/', '\'))
}
$stateRoot = Get-NativeIoPath $stateRoot
$previousZ2oHome = $env:Z2O_HOME
try {
$env:Z2O_HOME = $homeDir
$versionDir = Join-FilePath $stateRoot "runtime/$Version/$target"
$installed = Join-FilePath $versionDir 'z2o.exe'
$receipt = Join-FilePath $versionDir 'runtime.json'
$ocr = Join-FilePath $versionDir 'ocr'
$logs = Join-FilePath $stateRoot "logs/$Version/$target"
$lockDir = Join-FilePath $stateRoot "locks/$Version/$target"
$mode = if ($OcrWorker) { 'ocr' } else { 'runtime' }
$lockPath = Join-FilePath $lockDir 'runtime.lock'
$cache = Join-FilePath $stateRoot "cache/downloads/$Version/$target"
$asset = "z2o-$target.exe"
$runtimeAsset = "z2o-runtime-$target.zip"
$ocrAsset = "z2o-ocr-$target.zip"
$proxy = @($env:Z2O_PROXY, $env:HTTPS_PROXY, $env:ALL_PROXY) | Where-Object { $_ } | Select-Object -First 1

function Get-ReparseTag([string]$Path) {
  if (-not ('Z2o.RuntimeReparsePoint' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Z2o {
  public static class RuntimeReparsePoint {
    [StructLayout(LayoutKind.Sequential)]
    private struct AttributeTagInfo { public uint Attributes, Tag; }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, uint share,
        IntPtr security, uint disposition, uint flags, IntPtr template);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle handle,
        int infoClass, out AttributeTagInfo info, uint size);

    public static uint ReadTag(string path) {
      // OPEN_EXISTING, BACKUP_SEMANTICS | OPEN_REPARSE_POINT: inspect the entry itself.
      using (var handle = CreateFileW(path, 0, 7, IntPtr.Zero, 3, 0x02200000, IntPtr.Zero)) {
        if (handle.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        AttributeTagInfo info;
        if (!GetFileInformationByHandleEx(handle, 9 /* FileAttributeTagInfo */, out info, 8))
          throw new Win32Exception(Marshal.GetLastWin32Error());
        if (info.Tag == 0) throw new InvalidOperationException("Missing reparse tag (0x00000000)");
        return info.Tag;
      }
    }
  }
}
'@
  }
  try { [Z2o.RuntimeReparsePoint]::ReadTag((Get-NativeIoPath $Path)) }
  catch { throw "Cannot inspect reparse tag for $Path ($_)" }
}

function Test-CloudDirectoryTag([uint32]$Tag) {
  # MS-FSCC: CLOUD and CLOUD_1 through CLOUD_F differ only in bits 12-15.
  return ($Tag -band 0xFFFF0FFFL) -eq 0x9000001AL
}

function Assert-RealDirectory([string]$Path, [switch]$CheckOnly) {
  # Inspect each existing ancestor before traversing the next component.
  $full = Get-PublicPath $Path
  $probe = [IO.Path]::GetPathRoot($full)
  $parts = @('') + ($full.Substring($probe.Length) -split '[\\/]')
  foreach ($part in $parts) {
    if ($part) { $probe = [IO.Path]::Combine($probe, $part) }
    try { $attributes = [IO.File]::GetAttributes((Get-NativeIoPath $probe)) }
    catch [IO.FileNotFoundException] { break }
    catch [IO.DirectoryNotFoundException] { break }
    if (-not ($attributes -band [IO.FileAttributes]::Directory)) { throw "Refusing non-directory path: $probe" }
    if ($attributes -band [IO.FileAttributes]::ReparsePoint) {
      $tag = Get-ReparseTag $probe
      if (-not (Test-CloudDirectoryTag $tag)) {
        throw ("Refusing reparse directory: {0} (0x{1:X8})" -f $probe, $tag)
      }
    }
  }
  if (-not $CheckOnly) { [IO.Directory]::CreateDirectory((Get-NativeIoPath $full)) | Out-Null }
}
function Receive-Asset([string]$Name, [string]$Destination, [int]$MaxSeconds) {
  if (-not $script:proxy) {
    try {
      $systemProxy = [Net.WebRequest]::GetSystemWebProxy().GetProxy([uri]$url)
      if ($systemProxy -and $systemProxy.Authority -ne ([uri]$url).Authority) { $script:proxy = $systemProxy.AbsoluteUri }
    } catch { Write-Verbose 'Windows proxy discovery unavailable' }
  }
  $routes = @('direct')
  if ($proxy) {
    $routes = if ($downloadHost -eq 'github' -and $env:Z2O_PROXY) { @('proxy','direct') } else { @('direct','proxy') }
  }
  foreach ($route in $routes) {
    $proxyArgs = if ($route -eq 'proxy') { @('--proxy', $proxy, '--noproxy', 'unused.invalid') } else { @('--noproxy', '*') }
    # Resume from the ~/.z2o cache so an interrupted run continues.
    & curl.exe --disable @proxyArgs -fsSL --connect-timeout 10 --max-time $MaxSeconds --speed-limit 1024 --speed-time 25 --retry 1 --retry-max-time 15 --continue-at - --output $Destination "$url/$Name"
    if ($LASTEXITCODE -eq 0) { return }
    if ($LASTEXITCODE -eq 33) {
      Remove-Item -LiteralPath $Destination -Force -ErrorAction SilentlyContinue
      & curl.exe --disable @proxyArgs -fsSL --connect-timeout 10 --max-time $MaxSeconds --speed-limit 1024 --speed-time 25 --output $Destination "$url/$Name"
      if ($LASTEXITCODE -eq 0) { return }
    }
  }
  throw "Download failed for $Name from $url. Check connectivity and the configured proxy."
}
function Get-Sha256([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant() }
function Read-Checksum([string]$Name) {
  foreach ($line in Get-Content -LiteralPath $sums) {
    if ($line.Trim() -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($Name))$") { return $Matches[1].ToLowerInvariant() }
  }
}
function Receive-VerifiedAsset([string]$Name, [string]$Expected, [string]$Part, [int]$MaxSeconds) {
  if (-not $Expected) { throw "Missing checksum for $Name" }
  if ((Test-Path -LiteralPath $Part -PathType Leaf) -and (Get-Sha256 $Part) -eq $Expected) { return }
  Receive-Asset $Name $Part $MaxSeconds
  if ((Get-Sha256 $Part) -ne $Expected) {
    Remove-Item -LiteralPath $Part -Force
    throw "SHA-256 mismatch for $Name"
  }
}
function Test-Z2oRuntime([string]$Executable) {
  if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) { return $false }
  try {
    # Windows PowerShell 5.1 treats native stderr timing messages as errors.
    $output = & { $ErrorActionPreference = 'Continue'; Invoke-Z2oExecutable $Executable @('--version') -Seconds $TimeoutSeconds -Quiet }
    $info = $output | Out-String | ConvertFrom-Json -ErrorAction Stop
    return $LASTEXITCODE -eq 0 -and $info.engine -ceq 'rust' -and $info.version -ceq $Version
  } catch { if ($_.Exception.GetBaseException() -is [TimeoutException]) { throw }; return $false }
}
function Test-OcrAt([string]$Directory) {
  # A complete OCR package mirrors the bundled manifest: package.json bytes
  # equal package.sha256 and every listed asset matches its recorded digest.
  $manifest = Join-FilePath $Directory 'package.json'
  $seal = Join-FilePath $Directory 'package.sha256'
  if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { return $false }
  if (-not (Test-Path -LiteralPath $seal -PathType Leaf)) { return $false }
  try {
    $expected = (Get-Content -LiteralPath $seal -Raw).Trim().ToLowerInvariant()
    if ($expected -notmatch '^[0-9a-f]{64}$') { return $false }
    if ((Get-Sha256 $manifest) -ne $expected) { return $false }
    $data = Get-Content -LiteralPath $manifest -Raw | ConvertFrom-Json
    $assets = @()
    if ($data.runtime -and $data.runtime.file) { $assets += @($data.runtime.file) }
    foreach ($dep in @($data.runtime.dependencies)) { if ($dep) { $assets += $dep } }
    foreach ($profileName in @('tiny','small','medium')) {
      $p = $data.profiles.$profileName
      if ($p) { $assets += @($p.detector, $p.recognizer, $p.dictionary) }
    }
    $aux = $data.auxiliary
    if ($aux) {
      if ($aux.orientation) { $assets += $aux.orientation }
      if ($aux.layout) { $assets += $aux.layout }
      if ($aux.table_structure) { $assets += @($aux.table_structure.model, $aux.table_structure.dictionary) }
      if ($aux.table_cells_wired) { $assets += $aux.table_cells_wired }
      if ($aux.table_cells_wireless) { $assets += $aux.table_cells_wireless }
    }
    foreach ($a in $assets) {
      if (-not $a.path -or $a.path -eq 'package.json') { continue }
      $file = Join-FilePath $Directory $a.path
      if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return $false }
      if ((Get-Sha256 $file) -ne ([string]$a.sha256).ToLowerInvariant()) { return $false }
    }
    return $true
  } catch { return $false }
}
function Test-OcrReady { return (Test-OcrAt $ocr) }
function Test-RuntimeReceipt {
  # Installed only when the receipt matches this exact version/target/layout and
  # the executable still hashes to the recorded SHA-256.
  if (-not (Test-Path -LiteralPath $receipt -PathType Leaf)) { return $false }
  if (-not (Test-Path -LiteralPath $installed -PathType Leaf)) { return $false }
  try {
    $r = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
    if ($r.version -cne $Version -or $r.target -cne $target) { return $false }
    if ([int]$r.schema_version -ne 1 -or [int]$r.layout -ne 2) { return $false }
    if ([string]::IsNullOrWhiteSpace([string]$r.sha256)) { return $false }
    if ((Get-Sha256 $installed) -ne ([string]$r.sha256).ToLowerInvariant()) { return $false }
    $nativeHash = if ($r.PSObject.Properties['native_pdf_sha256']) { [string]$r.native_pdf_sha256 } else { '' }
    if ($nativeHash) {
      $bridge = Join-FilePath $versionDir 'pdf-native\z2o_pdf_native.dll'
      if ((Get-Sha256 $bridge) -ne $nativeHash) { return $false }
    }
  } catch { return $false }
  return (Test-Z2oRuntime $installed)
}
function Expand-NativeRuntimeArchive([string]$Archive, [string]$Destination) {
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $zip = [IO.Compression.ZipFile]::OpenRead($Archive)
  try {
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($entry in $zip.Entries) {
      $name = $entry.FullName.Replace('\','/')
      $parts = $name.TrimEnd('/').Split('/')
      if ($name -cne 'z2o.exe' -and $parts[0] -cne 'pdf-native') { throw "Unexpected runtime archive entry: $name" }
      foreach ($part in $parts) {
        if (!$part -or $part.EndsWith('.') -or $part.EndsWith(' ') -or
            $part.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0 -or
            $part -match '^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)') {
          throw "Invalid runtime archive entry: $name"
        }
      }
      if (-not $seen.Add(($parts -join '/'))) { throw "Duplicate runtime archive entry: $name" }
      $output = Join-FilePath $Destination ($parts -join '\')
      if ($name.EndsWith('/')) {
        [void][IO.Directory]::CreateDirectory($output)
      } else {
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output))
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $output)
      }
    }
  } finally { $zip.Dispose() }
}
function Write-RuntimeReceipt([string]$Sha256) {
  $payload = [ordered]@{ schema_version = 1; layout = 2; version = $Version; target = $target; asset = $asset; sha256 = $Sha256; ocr = [bool](Test-OcrReady) }
  $bridge = Join-FilePath $versionDir 'pdf-native\z2o_pdf_native.dll'
  if (Test-Path -LiteralPath $bridge -PathType Leaf) { $payload['native_pdf_sha256'] = Get-Sha256 $bridge }
  $tmp = Join-FilePath $versionDir ('.receipt-' + [guid]::NewGuid().ToString('N'))
  try {
    [IO.File]::WriteAllText($tmp, ($payload | ConvertTo-Json -Compress) + "`n")
    if (Test-Path -LiteralPath $receipt -PathType Leaf) {
      $backup = "$tmp.bak"
      [IO.File]::Replace($tmp, $receipt, $backup)
      [IO.File]::Delete($backup)
    } else {
      [IO.File]::Move($tmp, $receipt)
    }
  } finally {
    [IO.File]::Delete($tmp)
  }
}
function Sync-OcrReceipt {
  if (-not (Test-Path -LiteralPath $receipt -PathType Leaf)) { return }
  $saved = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
  if (-not (Test-RuntimeReceipt)) { throw 'Cannot refresh OCR receipt: installed runtime failed verification' }
  if ($saved.ocr -ne $true) { Write-RuntimeReceipt $saved.sha256 }
}
function Start-OcrWorker([string]$Region) {
  $previousRegion = $env:Z2O_NETWORK_REGION
  try {
    Assert-RealDirectory $logs
    if ($Region) { $env:Z2O_NETWORK_REGION = $Region }
    Start-Process -FilePath (Get-Process -Id $PID).Path -WindowStyle Hidden `
      -ArgumentList '-NoProfile', '-File', ('"' + $PSCommandPath + '"'), '-Version', $Version, '-OcrWorker' `
      -RedirectStandardOutput (Join-FilePath $logs ('ocr-' + $PID + '.out.log')) `
      -RedirectStandardError (Join-FilePath $logs ('ocr-' + $PID + '.err.log'))
  } catch { Write-Warning 'OCR background worker could not start. Re-run runtime setup to retry.' }
  finally { $env:Z2O_NETWORK_REGION = $previousRegion }
}
function Invoke-LegacyMigration {
  if (-not $SkillRoot) { return }
  if (-not (Test-Path -LiteralPath $installed -PathType Leaf)) { return }
  # A legacy profile must not be silently dropped: surface a migration failure
  # so the caller can retry rather than switching over with stale state.
  $legacy = Join-FilePath $SkillRoot 'user/profile.json'
  $required = Test-Path -LiteralPath (Get-NativeIoPath ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($legacy))) -PathType Leaf
  $profilePath = Join-FilePath $stateRoot 'profile.json'
  $existing = Test-Path -LiteralPath $profilePath
  $command = @('migrate-legacy', $SkillRoot)
  $payload = ''
  if ($existing) {
    # Older verified assets skip validation in migrate-legacy. Their read-only
    # load operation validates existing state without replacing its bytes.
    $command = @('invoke','-')
    $payload = @{schema_version=1; operation='user_profile.load'; args=@(); kwargs=@{skill_root=$SkillRoot;verify_paths=$false}} | ConvertTo-Json -Depth 4 -Compress
  }
  try {
    $messages = @(Invoke-Z2oExecutable $installed $command -InputText $payload -Seconds $TimeoutSeconds 2>&1)
    if ($LASTEXITCODE -ne 0) {
      $detail = ($messages | Where-Object { $_ -is [Management.Automation.ErrorRecord] }) -join [Environment]::NewLine
      $path = if ($existing) { Get-PublicPath $profilePath } else { $legacy }
      throw "Cannot migrate profile at $path ($detail)"
    }
  } catch {
    if ($existing -or $required -or $_.Exception.GetBaseException() -is [TimeoutException]) { throw }
    Write-Verbose 'Legacy profile migration unavailable'
  }
}
function Complete-Runtime([string]$Region) {
  Invoke-LegacyMigration
  if (-not (Test-OcrReady) -or (Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json).ocr -ne $true) { Start-OcrWorker $Region }
  Get-PublicPath $installed
}
function Get-ReadyRuntime {
$region = $env:Z2O_NETWORK_REGION
if ($region) { $region = $region } else {
  $trace = & curl.exe --disable --noproxy '*' -fsS --connect-timeout 2 --max-time 3 'https://www.cloudflare.com/cdn-cgi/trace' 2>$null
  $location = @($trace) | Where-Object { $_ -cmatch '^loc=[A-Z]{2}$' } | Select-Object -First 1
  $region = if ($location) { $location.Substring(4) } else { 'unknown' }
}
if ($region -eq 'CN') {
  $downloadHost = 'cnb'
  $url = "https://cnb.cool/lyingTree/zotero-to-obsidian-skills/-/releases/download/$Version"
} else {
  $downloadHost = 'github'
  $url = "https://github.com/lyingTree/zotero-to-obsidian-skills/releases/download/$Version"
}
$state = Join-FilePath $cache $downloadHost
$sums = Join-FilePath $state 'SHA256SUMS.txt'

# The state root and the directories we create must not be a symlink or a plain
# file anywhere along their path.
foreach ($needed in @($stateRoot, $versionDir, $state, $lockDir)) {
  Assert-RealDirectory $needed -CheckOnly
}
# Fast path: a verified receipt for this version needs no lock or download.
if (-not $OcrWorker -and (Test-RuntimeReceipt)) { Complete-Runtime $region; return }


$lock = $null
$stage = $null
$lockFile = $null
try {
  Assert-RealDirectory $versionDir
  Assert-RealDirectory $state
  Assert-RealDirectory $lockDir
  if (-not $OcrWorker -and -not (Test-OcrReady)) { Assert-RealDirectory $logs }
  # Lock file live only while this process runs; a crash leaves a closed
  # handle rather than a stale directory.
  $deadline = [DateTime]::UtcNow.AddMinutes(2)
  while ($true) {
    try { $lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None'); break }
    catch [IO.IOException] {
      if ($OcrWorker) { return }
      if ([DateTime]::UtcNow -ge $deadline) { throw "Runtime download already in progress: $lockPath" }
      Start-Sleep -Seconds 1
    }
  }
  if ($OcrWorker) { if (Test-OcrReady) { Sync-OcrReceipt; return } }
  elseif (Test-RuntimeReceipt) { Complete-Runtime $region; return }

  $needsReleaseChecksums = if ($OcrWorker) { -not $LocalOcrDir } else { -not ($LocalAsset -and $LocalExpectedSha) }
  if ($needsReleaseChecksums -and -not (Test-Path -LiteralPath $sums -PathType Leaf)) {
    $tempSums = Join-FilePath $state ('SHA256SUMS.part')
    Receive-Asset 'SHA256SUMS.txt' $tempSums 30
    Move-Item -LiteralPath $tempSums -Destination $sums -Force
  }

  if (-not $OcrWorker) {
    $stage = Join-FilePath $versionDir ('.stage-' + [guid]::NewGuid().ToString('N'))
    Assert-RealDirectory $stage
    if ($LocalAsset) {
      $source = Get-NativeIoPath ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LocalAsset))
      $expected = if ($LocalExpectedSha) { $LocalExpectedSha.ToLowerInvariant() } else { Read-Checksum $asset }
      if (-not $expected) { throw "Missing checksum for $asset" }
    } elseif (Read-Checksum $runtimeAsset) {
      $archive = Join-FilePath $state "$runtimeAsset.part"
      Receive-VerifiedAsset $runtimeAsset (Read-Checksum $runtimeAsset) $archive 900
      Expand-NativeRuntimeArchive $archive $stage
      $source = Join-FilePath $stage 'z2o.exe'
      $expected = Read-Checksum $asset
      if (-not (Test-Path -LiteralPath (Join-FilePath $stage 'pdf-native\z2o_pdf_native.dll') -PathType Leaf)) {
        throw 'Native PDF library missing from verified runtime archive'
      }
      $description = (& $source describe | Out-String) | ConvertFrom-Json
      if ($LASTEXITCODE -ne 0 -or $description.native_pdf.status -cne 'available') {
        throw 'Staged MuPDF and Poppler cannot be loaded'
      }
    } else {
      $source = Join-FilePath $state "$asset.part"
      $expected = Read-Checksum $asset
      Receive-VerifiedAsset $asset $expected $source 120
    }
    if ((Get-Sha256 $source) -ne $expected) { throw "SHA-256 mismatch for $asset" }
    if (-not (Test-Z2oRuntime $source)) { throw "Runtime $Version cannot start" }
    # Publish the executable atomically, then the receipt that certifies it.
    $candidate = Join-FilePath $stage '.candidate-z2o.exe'
    # Launch a separate image: SMB can retain an executable mapping after exit.
    $probe = Join-FilePath $stage '.probe-z2o.exe'
    Copy-Item -LiteralPath $source -Destination $probe
    if (-not (Test-Z2oRuntime $probe)) { throw "Staged runtime cannot start" }
    Copy-Item -LiteralPath $source -Destination $candidate
    if ((Get-Sha256 $candidate) -ne $expected) { throw "Staged runtime checksum mismatch" }
    if (Test-Path -LiteralPath $installed) {
      $backup = Join-FilePath $stage ('z2o-backup-' + [guid]::NewGuid().ToString('N'))
      # Windows can keep a just-verified image mapped briefly after exit.
      for ($attempt = 0; ; $attempt++) {
        try { [IO.File]::Replace($candidate, $installed, $backup); break }
        catch {
          if ($attempt -ge 19 -or ($_.Exception.GetBaseException().HResult -band 0xffff) -ne 32 -or
              [IO.File]::Exists($backup)) { throw }
          Start-Sleep -Milliseconds 250
        }
      }
    } else {
      try { [IO.File]::Move($candidate, $installed) }
      catch {
        $cause = $_.Exception.GetBaseException()
        if ($cause.HResult -ne -2147024891) { throw }
        throw [UnauthorizedAccessException]::new(
          "Atomic runtime rename denied at $installed (0x80070005). Verify rename permission or select a writable Z2O_HOME.", $cause)
      }
    }
    $stagedPdf = Join-FilePath $stage 'pdf-native'
    if (Test-Path -LiteralPath $stagedPdf -PathType Container) {
      $runtimePdf = Join-FilePath $versionDir 'pdf-native'
      $previousPdf = Join-FilePath $stage '.previous-pdf-native'
      Assert-RealDirectory $runtimePdf -CheckOnly
      $replacing = [IO.Directory]::Exists($runtimePdf)
      if ($replacing) { [IO.Directory]::Move($runtimePdf, $previousPdf) }
      try { [IO.Directory]::Move($stagedPdf, $runtimePdf) }
      catch {
        if ($replacing) { [IO.Directory]::Move($previousPdf, $runtimePdf) }
        throw
      }
    }
    Write-RuntimeReceipt (Get-Sha256 $installed)
    Complete-Runtime $region
    return
  }

  # OCR mode: unpack, verify the manifest and every asset, then publish.
  $stage = Join-FilePath $versionDir ('.stage-' + [guid]::NewGuid().ToString('N'))
  Assert-RealDirectory $stage
  if ($LocalOcrDir) {
    Copy-Item -LiteralPath (Get-NativeIoPath ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LocalOcrDir))) -Destination (Join-FilePath $stage 'ocr') -Recurse -Force
    $member = 'ocr'
  } else {
    $name = if (Read-Checksum $ocrAsset) { $ocrAsset } else { "z2o-skills-$target.zip" }
    $member = if ($name -eq $ocrAsset) { 'ocr' } else { 'skills/literature-zotero2obsidian/staged/ocr' }
    $expected = if ($LocalOcrExpectedSha) { $LocalOcrExpectedSha.ToLowerInvariant() } else { Read-Checksum $name }
    $archive = Join-FilePath $state "$name.part"
    Receive-VerifiedAsset $name $expected $archive 900
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
      foreach ($entry in $zip.Entries) {
        # Extended paths require backslashes and bypass normal Win32 cleanup.
        $nameInZip = $entry.FullName.Replace('/', '\')
        $parts = $nameInZip.TrimEnd('\').Split('\')
        foreach ($part in $parts) {
          if (!$part -or $part.EndsWith('.') -or $part.EndsWith(' ') -or
              $part.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0) {
            throw "Invalid archive entry: $nameInZip"
          }
        }
        $output = Join-FilePath $stage ($parts -join '\')
        if ($nameInZip.EndsWith('\')) {
          [IO.Directory]::CreateDirectory($output) | Out-Null
        } else {
          [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output)) | Out-Null
          [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $output)
        }
      }
    } finally { $zip.Dispose() }
  }
  $stagedOcr = Join-FilePath $stage $member
  if (-not (Test-OcrAt $stagedOcr)) { throw 'OCR package files do not match its manifest' }
  $previous = Join-FilePath $stage '.previous-ocr'
  $existingOcr = Get-Item -LiteralPath $ocr -Force -ErrorAction SilentlyContinue
  Assert-RealDirectory $ocr -CheckOnly
  if ($existingOcr) {
    if (@(Get-ChildItem -LiteralPath $ocr -Force).Count -gt 0) { [IO.Directory]::Move($ocr, $previous) }
    else { Remove-Item -LiteralPath $ocr -Force }
  }
  [IO.Directory]::Move($stagedOcr, $ocr)
  # Refresh the receipt only from the already-published, previously verified
  # executable; OCR alone never fabricates a runtime receipt.
  Sync-OcrReceipt
  'OCR package ready'
} finally {
  if ($stage -and (Test-Path -LiteralPath $stage)) {
    try {
      $resolved = (Resolve-Path -LiteralPath $stage).ProviderPath
      if ((Get-PublicPath ([IO.Path]::GetDirectoryName($resolved))) -eq (Get-PublicPath $versionDir)) { Remove-Item -LiteralPath $resolved -Recurse -Force }
    } catch { Write-Verbose 'Staging cleanup skipped' }
  }
  if ($lock) { $lock.Dispose() }
}
}
if ($PSBoundParameters.ContainsKey('Run')) {
  if ($null -eq $Run) { $Run = @() }
  $ready = Get-ReadyRuntime
  $inputOptions = @{ InputText = $requestInput }
  if ($StderrFile) {
    $inputOptions.StderrFile = Get-NativeIoPath ($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($StderrFile))
  }
  Invoke-Z2oExecutable $ready $Run -Seconds $TimeoutSeconds @inputOptions
  exit $LASTEXITCODE
} else { Get-ReadyRuntime }
} finally { $env:Z2O_HOME = $previousZ2oHome }
}
