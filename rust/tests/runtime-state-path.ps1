#Requires -Version 5.1
param(
  [Parameter(Mandatory)][string]$LocalAsset,
  [Parameter(Mandatory)][string]$LocalExpectedSha,
  [string]$BuiltAsset,
  [switch]$RequireUncInstall,
  [ValidateRange(1,100)][int]$TimeoutRounds = 1,
  [Parameter(Mandatory)][string]$ScratchParent
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$bootstrap = Join-Path $repo 'literature-zotero2obsidian/scripts/ensure-runtime.ps1'
. (Join-Path (Split-Path $bootstrap) 'runtime-process.ps1')
$version = (Get-Content (Join-Path $repo 'VERSION') -Raw).Trim()
$parent = (Get-Item -LiteralPath $ScratchParent).FullName
$scratch = Join-Path $parent ('runtime-path-' + [guid]::NewGuid().ToString('N'))
$junction = Join-Path $scratch 'redirect'
$symlink = Join-Path $scratch 'symlink'
$previousHome = $env:Z2O_HOME
$previousRegion = $env:Z2O_NETWORK_REGION
# Isolate the optional background OCR download in this offline runtime test.
function Start-Process {}
function curl.exe { throw 'Unexpected network request' }
function New-PaddedPath([string]$Base, [int]$Length) {
  if ($Base.Length -gt $Length -or $Base.Length + 1 -eq $Length) { throw "Cannot pad $Base to $Length" }
  while ($Base.Length -lt $Length) {
    $remaining = $Length - $Base.Length
    $count = [Math]::Min(40, $remaining - 1)
    if ($remaining - $count - 1 -eq 1) { $count-- }
    $Base += '\' + ('x' * $count)
  }
  return $Base
}
$shortRoot = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory((Get-NativeIoPath $scratch)) | Out-Null
try {
  [IO.Directory]::CreateDirectory((Get-NativeIoPath $shortRoot)) | Out-Null
  $env:Z2O_NETWORK_REGION = 'offline'
  $env:Z2O_HOME = Join-Path $scratch 'home'
  # Bootstrap also expects a cached release checksum list when using a local asset.
  $target = switch ([Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()) {
    X64 { 'x86_64-pc-windows-msvc' }
    Arm64 { 'aarch64-pc-windows-msvc' }
    default { throw 'Unsupported test architecture' }
  }
  $cache = Join-Path $env:Z2O_HOME ".z2o/cache/downloads/$version/$target/github"
  $cache = Get-NativeIoPath $cache
  [IO.Directory]::CreateDirectory((Get-NativeIoPath $cache)) | Out-Null
  [IO.File]::WriteAllText([IO.Path]::Combine($cache, 'SHA256SUMS.txt'), "$LocalExpectedSha  z2o-$target.exe")
  $argsForInstall = @{ Version=$version; LocalAsset=$LocalAsset; LocalExpectedSha=$LocalExpectedSha; SkillRoot=$scratch }
  $installed = & $bootstrap @argsForInstall
  if ((Get-FileHash -LiteralPath (Get-NativeIoPath $installed)).Hash -ne $LocalExpectedSha) { throw 'Installed hash mismatch' }
  $installedIo = Get-NativeIoPath $installed
  $receiptPath = [IO.Path]::Combine([IO.Path]::GetDirectoryName($installedIo), 'runtime.json')
  $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
  if ($receipt.sha256 -ne $LocalExpectedSha) { throw 'Receipt hash mismatch' }

  # Both destinations exist, so bootstrap must repair them via File.Replace.
  # The bootstrap just executed this image. Wait for Windows to release it.
  for ($attempt = 0; ; $attempt++) {
    try { [IO.File]::WriteAllText((Get-NativeIoPath $installedIo), 'damaged executable'); break }
    catch [IO.IOException] {
      if ($attempt -ge 19) { throw }
      Start-Sleep -Milliseconds 250
    }
  }
  [IO.File]::WriteAllText((Get-NativeIoPath $receiptPath), '{}')
  $exeBefore = (Get-FileHash -LiteralPath $installedIo).Hash
  $receiptBefore = (Get-FileHash -LiteralPath $receiptPath).Hash
  foreach ($win32 in 32,5) {
    $handle = $null
    try {
      if ($win32 -eq 32) { $handle = [IO.File]::Open((Get-NativeIoPath $installedIo), 'Open','Read','Read') }
      else { [IO.File]::SetAttributes($installedIo, 'ReadOnly') }
      try { & $bootstrap @argsForInstall; throw 'Replacement unexpectedly succeeded' }
      catch { if (($_.Exception.GetBaseException().HResult -band 0xffff) -ne $win32) { throw } }
      $entries = [IO.Directory]::GetFileSystemEntries([IO.Path]::GetDirectoryName($installedIo))
      if ($entries.Count -ne 2 -or (Get-FileHash -LiteralPath $installedIo).Hash -cne $exeBefore -or
          (Get-FileHash -LiteralPath $receiptPath).Hash -cne $receiptBefore) { throw "Failed replacement changed files (Win32=$win32)" }
    } finally {
      if ($handle) { $handle.Dispose() }
      if ($win32 -eq 5) { [IO.File]::SetAttributes($installedIo, 'Normal') }
    }
  }
  $repaired = & $bootstrap @argsForInstall
  if ($repaired -ne $installed -or (Get-FileHash -LiteralPath (Get-NativeIoPath $installed)).Hash -ne $LocalExpectedSha) {
    throw 'Executable replacement failed'
  }
  if ((Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json).sha256 -ne $LocalExpectedSha) {
    throw 'Receipt replacement failed'
  }

  # LocalAsset tests distribution checksums and receipt repair. Migration
  # and long paths require a CLI built from the checkout under test.
  if (!$BuiltAsset) {
    $buildDir = Join-Path $shortRoot 'target'
    & cargo build --release --locked --offline --manifest-path (Join-Path $repo 'rust/Cargo.toml') --target-dir $buildDir
    if ($LASTEXITCODE) { throw 'Current CLI build failed' }
    $BuiltAsset = Join-Path $buildDir 'release/z2o.exe'
  }
  $BuiltAsset = (Get-Item -LiteralPath $BuiltAsset).FullName
  $builtSha = (Get-FileHash -LiteralPath $BuiltAsset).Hash
  $argsForInstall.LocalAsset = $BuiltAsset
  $argsForInstall.LocalExpectedSha = $builtSha
  $env:Z2O_HOME = Join-Path $scratch 'current-home'
  [IO.Directory]::CreateDirectory((Get-NativeIoPath (Join-Path $scratch 'user'))) | Out-Null
  [IO.File]::WriteAllText((Get-NativeIoPath (Join-Path $scratch 'user/profile.json')), '{"schema_version":1,"paths":{},"preferences":{"formula_table_enhancement":"native"}}')
  $savedHome = $env:Z2O_HOME
  $profilePath = Join-Path $savedHome '.z2o/profile.json'
  [IO.Directory]::CreateDirectory((Get-NativeIoPath (Split-Path $profilePath))) | Out-Null
  [IO.File]::WriteAllText((Get-NativeIoPath $profilePath), '{')
  foreach ($phase in 'install','receipt') {
    try { & $bootstrap @argsForInstall; throw "Accepted corrupt state on $phase" }
    catch { if (!$_.Exception.Message.Contains($profilePath) -or $_.Exception.Message -notmatch 'EOF') { throw } }
    if ([IO.File]::ReadAllText((Get-NativeIoPath $profilePath)) -cne '{') { throw "Corrupt state changed on $phase" }
  }
  [IO.File]::Delete((Get-NativeIoPath $profilePath))
  $aliasVault = Join-Path $scratch 'vault-marker'
  [IO.Directory]::CreateDirectory((Get-NativeIoPath "$aliasVault\nested")) | Out-Null
  $fields = @('skill','preferences.transparent_figure','work-equal','work-nested','work-dot','work-space')
  if ($aliasVault -match '^([a-z]):\\') {
    $uncVault = '\\localhost\' + $Matches[1] + '$' + $aliasVault.Substring(2)
    if ([IO.Directory]::Exists((Get-NativeIoPath $uncVault))) {
      [IO.File]::WriteAllText((Get-NativeIoPath "$aliasVault\marker"), 'drive')
      if ([IO.File]::ReadAllText((Get-NativeIoPath "$uncVault\marker")) -cne 'drive') { throw 'UNC marker mismatch' }
      [IO.File]::WriteAllText((Get-NativeIoPath "$uncVault\marker"), 'share')
      if ([IO.File]::ReadAllText((Get-NativeIoPath "$aliasVault\marker")) -cne 'share') { throw 'Drive marker mismatch' }
      $env:Z2O_HOME = Join-Path $scratch 'share-independent'
      $profileDir = Get-NativeIoPath "$env:Z2O_HOME\.z2o"
      [IO.Directory]::CreateDirectory($profileDir) | Out-Null
      $outside = Join-Path $scratch 'outside-share-vault'
      [IO.Directory]::CreateDirectory((Get-NativeIoPath $outside)) | Out-Null
      $separate = @{schema_version=1;paths=@{obsidian_vault_root=$uncVault;work_root=$outside};preferences=@{formula_table_enhancement='native'}}
      [IO.File]::WriteAllText([IO.Path]::Combine($profileDir,'profile.json'), ($separate | ConvertTo-Json -Depth 4))
      $null = Invoke-Z2oExecutable $BuiltAsset @('migrate-legacy',$scratch)
      if ($LASTEXITCODE) { throw 'Rejected independent sibling of UNC vault' }
      $fields += 'work-share'
    }
  }
  foreach ($field in $fields) {
    $bad = @{schema_version=1;paths=@{};preferences=@{formula_table_enhancement='native'}}
    if ($field -eq 'skill') { $bad.skill = 42 } elseif ($field -eq 'preferences.transparent_figure') { $bad.preferences.transparent_figure = @() }
    else {
      $bad.paths.obsidian_vault_root = "$scratch\WORKCASE"
      $bad.paths.work_root = if ($field -eq 'work-equal') { "$scratch\workcase" } elseif ($field -eq 'work-dot') { "$scratch\workcase." } elseif ($field -eq 'work-space') { "$scratch\workcase \nested" } else { "$scratch\workcase\nested" }
    }
    if ($field -eq 'work-share') {
      $bad.paths.obsidian_vault_root = $uncVault
      $bad.paths.work_root = "$aliasVault\nested"
    }
    $expectedField = if ($field -like 'work-*') { 'paths.work_root' } else { $field }
    $raw = $bad | ConvertTo-Json -Depth 4 -Compress
    foreach ($phase in 'legacy','no-legacy','reuse','direct') {
      $env:Z2O_HOME = Join-Path $scratch "$field-$phase"
      $options = $argsForInstall.Clone()
      if ($phase -eq 'no-legacy') { $options.SkillRoot = $shortRoot }
      if ($phase -eq 'reuse') { & $bootstrap @options | Out-Null }
      $path = Get-NativeIoPath (Join-Path $env:Z2O_HOME '.z2o/profile.json')
      [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)) | Out-Null
      [IO.File]::WriteAllText((Get-NativeIoPath $path),$raw)
      if ($phase -eq 'direct') {
        $messages = @(Invoke-Z2oExecutable $BuiltAsset @('migrate-legacy',$scratch) 2>&1)
        if (!$LASTEXITCODE -or ($messages -join ' ') -notmatch [regex]::Escape($expectedField)) { throw "Direct migration accepted $field or omitted field path" }
      } else {
        $caught = $null
        try { & $bootstrap @options | Out-Null } catch { $caught = $_ }
        if (!$caught -or !$caught.Exception.Message.Contains($expectedField + ' must')) { throw "Missing $field validation on $phase ($caught)" }
      }
      if ([IO.File]::ReadAllText((Get-NativeIoPath $path)) -cne $raw) { throw "Changed profile on $phase" }
    }
  }
  $uncInstalled = $false
  # shortRoot is a second owned temp directory and may be on a different volume.
  foreach ($local in @($scratch,$shortRoot)) {
    if ($local -notmatch '^([A-Za-z]):\\') { continue }
    $unc = '\\localhost\' + $Matches[1] + '$' + $local.Substring(2)
    if (![IO.Directory]::Exists((Get-NativeIoPath $unc))) { continue }
    $src = Get-NativeIoPath "$unc\rename-probe"
    [IO.File]::WriteAllText($src,'probe')
    $canRename = $true
    try { [IO.File]::Move($src,"$src.done") }
    catch {
      if ($_.Exception.GetBaseException().HResult -ne -2147024891) { throw }
      $canRename = $false
    }
    $env:Z2O_HOME = '\\?\unc\' + $unc.Substring(2) + '/shim/../unc-home'
    $dir = "$unc\unc-home\.z2o\runtime\$version\$target"
    if (!$canRename) {
      $failure = $null
      try { & $bootstrap @argsForInstall | Out-Null } catch { $failure = $_ }
      if (!$failure -or $failure.Exception.Message -notlike '*Atomic runtime rename denied*' -or
          $failure.Exception.GetBaseException().HResult -ne -2147024891) { throw "Unexpected UNC install outcome: $failure" }
      foreach ($name in 'z2o.exe','runtime.json') {
        if ([IO.File]::Exists((Get-NativeIoPath "$dir\$name"))) { throw "Incomplete UNC install published $name" }
      }
      Write-Output "PASS denied UNC rename leaves no installed runtime or receipt at $dir"
      continue
    }
    $actual = & $bootstrap @argsForInstall
    $uncReceipt = Get-Content -LiteralPath (Get-NativeIoPath "$dir\runtime.json") -Raw | ConvertFrom-Json
    if ($actual -cne "$dir\z2o.exe" -or $uncReceipt.sha256 -ne $LocalExpectedSha -or
        (Get-FileHash -LiteralPath (Get-NativeIoPath $actual)).Hash -ne $LocalExpectedSha -or
        ![IO.File]::Exists((Get-NativeIoPath "$unc\unc-home\.z2o\profile.json"))) { throw 'Extended UNC migration failed' }
    Write-Output "PASS extended UNC installation, receipt and migration at $dir"
    $uncInstalled = $true
    break
  }
  if (!$uncInstalled) {
    if ($RequireUncInstall) { throw 'Required positive UNC installation unavailable' }
    Write-Output 'SKIP positive UNC installation: no accessible test share with verified rename capability'
  }
  foreach ($invalidHome in '\\server','\\server\','\\?\unc\localhost','\\?\UNC\server\','//?/UNC/server','///server','//server') {
    $env:Z2O_HOME = $invalidHome
    try { & $bootstrap @argsForInstall; throw "Accepted incomplete UNC $invalidHome" }
    catch { if ($_.Exception.Message -cne 'Incomplete UNC path; expected a server and share') { throw } }
  }
  # A missing local skill file stops execution immediately after home syntax validation.
  foreach ($device in '\\.\','\\?\','//./','//?/') {
    $env:Z2O_HOME = $device
    try { & $bootstrap -SkillFile (Join-Path $shortRoot 'absent.md'); throw "Accepted device $device" }
    catch { if ($_.Exception.Message -cne 'Unsupported Windows device namespace; use a drive or UNC path') { throw } }
  }
  $env:Z2O_HOME = '//server/share'
  try { & $bootstrap -SkillFile (Join-Path $shortRoot 'absent.md'); throw 'Expected missing skill file' }
  catch { if ($_.Exception.GetBaseException() -isnot [IO.FileNotFoundException]) { throw } }
  $providerDir = Join-Path $scratch 'provider'
  $processDir = Join-Path $scratch 'process'
  [IO.Directory]::CreateDirectory((Get-NativeIoPath $providerDir)) | Out-Null
  [IO.Directory]::CreateDirectory((Get-NativeIoPath $processDir)) | Out-Null
  $oldProcessDir = [Environment]::CurrentDirectory
  Push-Location $providerDir
  try {
    [Environment]::CurrentDirectory = $processDir
    $driveRoot = [IO.Path]::GetPathRoot($providerDir)
    foreach ($inputHome in @('relative', ($driveRoot.Substring(0,2) + 'drive-relative'), ($providerDir.Substring(2) + '\root-relative'))) {
      $expectedHome = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($inputHome)
      $env:Z2O_HOME = $inputHome
      $result = & $bootstrap @argsForInstall
      $expectedExe = Join-Path $expectedHome ".z2o/runtime/$version/$target/z2o.exe"
      if ($result -cne $expectedExe -or (Get-FileHash -LiteralPath (Get-NativeIoPath $expectedExe)).Hash -ne $builtSha) { throw 'Install escaped the PowerShell location' }
      foreach ($file in @('profile.json', "locks/$version/$target/runtime.lock", "runtime/$version/$target/runtime.json")) {
        if (-not [IO.File]::Exists((Get-NativeIoPath (Join-Path $expectedHome ".z2o/$file")))) { throw "Missing state file $file" }
      }
      if ([IO.Directory]::GetFileSystemEntries((Get-NativeIoPath $processDir)).Length) { throw 'State leaked into process location' }
    }
  } finally {
    Pop-Location
    [Environment]::CurrentDirectory = $oldProcessDir
  }

  $callerSkill = Join-Path $repo 'literature-zotero2obsidian/SKILL.md'
  function Test-RunStreams {
    $request = '{"schema_version":1,"operation":"deterministic_stage_checks.author_token","args":[["Smith","Jones"]],"kwargs":{}}'
    $file = Join-Path $shortRoot 'request.json'
    [IO.File]::WriteAllText((Get-NativeIoPath $file), $request)
    $expected = & $bootstrap @argsForInstall -Run @('invoke', $file)
    if ($LASTEXITCODE -or -not $expected) { throw 'File invocation failed' }
    $actual = $request | & $bootstrap @argsForInstall -Run @('invoke','-')
    if ($LASTEXITCODE -or $actual -cne $expected) { throw 'Pipeline invocation differs from request file' }
    $errPath = Join-Path $shortRoot 'missing.err'
    $actual = & $bootstrap @argsForInstall -Run @('describe','missing_operation') 2> $errPath
    $exitCode = $LASTEXITCODE
    $diagnostic = @(Get-Content $errPath | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.error })
    if ($actual -or $exitCode -ne 1 -or $diagnostic.Count -ne 1 -or $diagnostic[0].message -notmatch 'missing_operation') {
      throw 'Missing operation diagnostics or wrong exit code'
    }
  }
  $env:Z2O_HOME = $savedHome
  Test-RunStreams
  foreach ($length in @(371,391,422)) {
    $longHome = New-PaddedPath $scratch $length
    $env:Z2O_HOME = $longHome
    $result = & $bootstrap @argsForInstall
    $io = '\\?\' + $result
    if ((Get-FileHash -LiteralPath $io).Hash -ne $builtSha) { throw 'Long path executable hash mismatch' }
    $longReceipt = [IO.Path]::Combine([IO.Path]::GetDirectoryName($io), 'runtime.json')
    if (([IO.File]::ReadAllText((Get-NativeIoPath $longReceipt)) | ConvertFrom-Json).sha256 -ne $builtSha) { throw 'Long path receipt mismatch' }
    $info = & $bootstrap -SkillFile $callerSkill -SkillRoot $providerDir -Run @('--version') | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $info.version -ne $version) { throw 'Version invocation failed' }
    $migration = & $bootstrap -SkillFile $callerSkill -SkillRoot $providerDir -Run @('migrate-legacy', $providerDir) | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $migration.reason -ne 'no_legacy' -or ![IO.File]::Exists((Get-NativeIoPath "\\?\$longHome\.z2o\profile.json"))) { throw 'Migration invocation failed' }
    if ($length -eq 371) { Test-RunStreams }
    # Repair the missing OCR bundle locally and confirm the receipt can be replaced.
    $ocrFixture = Join-Path $shortRoot 'ocr-fixture'
    [IO.Directory]::CreateDirectory((Get-NativeIoPath $ocrFixture)) | Out-Null
    $model = Join-Path $ocrFixture 'runtime.dll'
    [IO.File]::WriteAllText((Get-NativeIoPath $model), 'fixture')
    $manifest = Join-Path $ocrFixture 'package.json'
    $payload = @{runtime=@{file=@{path='runtime.dll';sha256=(Get-FileHash $model).Hash}}}
    [IO.File]::WriteAllText((Get-NativeIoPath $manifest), ($payload | ConvertTo-Json -Depth 5))
    [IO.File]::WriteAllText((Get-NativeIoPath (Join-Path $ocrFixture 'package.sha256')), (Get-FileHash $manifest).Hash)
    $sumsPath = "\\?\$longHome\.z2o\cache\downloads\$version\$target\github\SHA256SUMS.txt"
    [IO.File]::WriteAllText((Get-NativeIoPath $sumsPath), "$builtSha  z2o-$target.exe")
    & $bootstrap -Version $version -OcrWorker -LocalOcrDir $ocrFixture | Out-Null
    if (([IO.File]::ReadAllText((Get-NativeIoPath $longReceipt)) | ConvertFrom-Json).ocr -ne $true) { throw 'Long path OCR receipt mismatch' }
    if ($length -eq 391) {
      Add-Type -AssemblyName System.IO.Compression.FileSystem
      $archiveRoot = Join-Path $shortRoot 'zip-input'
      [IO.Directory]::CreateDirectory((Get-NativeIoPath $archiveRoot)) | Out-Null
      Copy-Item $ocrFixture (Join-Path $archiveRoot 'ocr') -Recurse
      $zip = Join-Path $shortRoot 'ocr.zip'
      [IO.Compression.ZipFile]::CreateFromDirectory((Get-NativeIoPath $archiveRoot), (Get-NativeIoPath $zip))
      $assetName = "z2o-ocr-$target.zip"
      $archivePart = [IO.Path]::Combine([IO.Path]::GetDirectoryName($sumsPath), "$assetName.part")
      [IO.File]::Copy((Get-NativeIoPath $zip), $archivePart)
      [IO.File]::WriteAllText((Get-NativeIoPath $sumsPath), "$( (Get-FileHash $zip).Hash )  $assetName")
      $installedModel = [IO.Path]::Combine([IO.Path]::GetDirectoryName($io), 'ocr\runtime.dll')
      [IO.File]::WriteAllText((Get-NativeIoPath $installedModel), 'damaged')
      & $bootstrap -Version $version -OcrWorker | Out-Null
      if ([IO.File]::ReadAllText((Get-NativeIoPath $installedModel)) -ne 'fixture') { throw 'Cached OCR archive repair failed' }
    }
    Write-Output "PASS home=$length version=$($info.version) migration=$($migration.reason)"
  }
  $env:Z2O_HOME = $savedHome
  $homePath = $env:Z2O_HOME
  New-Item -ItemType Junction -Path $junction -Target $homePath | Out-Null
  # Load the actual guard in an isolated scope, exercising it with synthetic
  # tags on a real reparse entry even on runners without a Cloud Files provider.
  & {
    . $bootstrap @argsForInstall | Out-Null
    function Get-ReparseTag([string]$Path) {
      if ($Path -eq $junction) { return $testTag }
      return [Z2o.RuntimeReparsePoint]::ReadTag($Path)
    }
    foreach ($variant in 0..15) {
      $testTag = [uint32](0x9000001AL + ($variant -shl 12))
      if (-not (Test-CloudDirectoryTag $testTag)) { throw "Rejected cloud tag $testTag" }
      Assert-RealDirectory $junction -CheckOnly
    }
    foreach ($testTag in @(0L,0xA000000CL,0xA0000003L,0x80000018L,0x9000001CL,0x9001001AL,0x0900F01AL,0xDEADBEEFL)) {
      if (Test-CloudDirectoryTag $testTag) { throw "Accepted tag $testTag" }
      try { Assert-RealDirectory $junction -CheckOnly; throw "Allowed directory tag $testTag" }
      catch { if ($_.Exception.Message -ne ("Refusing reparse directory: {0} (0x{1:X8})" -f $junction,$testTag)) { throw } }
    }
  }

  $blocking = Join-Path $shortRoot 'block.exe'
  $code = Join-Path $shortRoot 'block.cs'
  [IO.File]::WriteAllText((Get-NativeIoPath $code), 'class Block { static void Main() { System.Threading.Thread.Sleep(60000); } }')
  & "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:exe "/out:$blocking" $code
  if ($LASTEXITCODE) { throw 'Timeout fixture compilation failed' }
  $env:Z2O_HOME = Join-Path $scratch 'timeout-home'
  try {
    & $bootstrap -Version $version -TimeoutSeconds 1 -LocalAsset $blocking -LocalExpectedSha (Get-FileHash $blocking).Hash
    throw 'Blocking runtime unexpectedly returned'
  } catch { if ($_.Exception.GetBaseException() -isnot [TimeoutException]) { throw } }
  $lockPath = Join-Path $env:Z2O_HOME ".z2o/locks/$version/$target/runtime.lock"
  [IO.File]::Open((Get-NativeIoPath $lockPath), 'Open', 'ReadWrite', 'None').Dispose()
  $env:Z2O_HOME = $savedHome

  $probe = Join-Path $shortRoot 'probe.exe'
  $code = Join-Path $shortRoot 'probe.rs'
  $source = @"
use std::{env, fs, process::{self, Command}, thread, time::Duration};
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.is_empty() { print!("zero"); return; }
    match args[0].as_str() {
        "--version" => println!(r#"{{"engine":"rust","version":"$version"}}"#),
        "migrate-legacy" => (),
        "spawn" | "retain" => {
            Command::new(env::current_exe().unwrap()).arg("mark").arg(&args[1]).spawn().unwrap();
            while !std::path::Path::new(&args[1]).is_file() { thread::sleep(Duration::from_millis(5)); }
            if args[0] == "spawn" { thread::sleep(Duration::from_secs(60)); }
        }
        "mark" => {
            let nonce = env::var("Z2O_TEST_NONCE").unwrap();
            fs::write(&args[1], format!("{} {}", process::id(), nonce)).unwrap();
            thread::sleep(Duration::from_secs(60));
        }
        "brief" => thread::sleep(Duration::from_secs(2)),
        "sleep" => thread::sleep(Duration::from_secs(60)),
        "read" => {
            use std::io::Read;
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            if let Some(marker) = args.get(1) { fs::write(marker, input.len().to_string()).unwrap(); }
            print!("{}", input.len());
        }
        "hold" => {
            use std::os::windows::io::AsRawHandle;
            #[link(name = "kernel32")]
            extern "system" {
                fn GetFinalPathNameByHandleW(h: *mut std::ffi::c_void, p: *mut u16, n: u32, flags: u32) -> u32;
            }
            let mut path = [0u16; 32768];
            let n = unsafe { GetFinalPathNameByHandleW(std::io::stdout().as_raw_handle(),
                path.as_mut_ptr(), path.len() as u32, 0) } as usize;
            assert!(n > 0 && n < path.len());
            fs::write(&args[1], String::from_utf16(&path[..n]).unwrap()).unwrap();
            while !std::path::Path::new(&args[2]).exists() { thread::sleep(Duration::from_millis(20)); }
        }
        "bulk" => {
            print!("{}", "o".repeat(128 * 1024));
            eprint!("{}\r\n", "e".repeat(128 * 1024));
        }
        "" if args.iter().all(String::is_empty) => print!("{}", vec!["empty"; args.len()].join(",")),
        _ => {
            print!("stdout");
            eprint!("STDERR_MARKER\r\n");
            process::exit(37);
        }
    }
}
"@
  [IO.File]::WriteAllText((Get-NativeIoPath $code), $source)
  & rustc --edition 2021 -C debuginfo=0 -o $probe $code
  if ($LASTEXITCODE) { throw 'Probe compilation failed' }
  # Each child signals readiness after opening its streams, then waits for release.
  $runs = @()
  $unrelated = Join-Path $shortRoot 'unrelated'
  $sentinel = [IO.File]::Open((Get-NativeIoPath $unrelated),'CreateNew','Write',([IO.FileShare]::Read -bor [IO.FileShare]::Inheritable))
  try {
    foreach ($name in 'A','B') {
      $base = Join-Path $shortRoot $name
      $ps = [PowerShell]::Create()
      $null = $ps.AddScript({
        param($launcher,$probe,$base)
        $ErrorActionPreference = 'Stop'
        . $launcher
        Invoke-Z2oExecutable $probe @('hold',"$base.ready","$base.release") -StderrFile "$base.err" -Seconds 60
        if ($LASTEXITCODE) { throw "hold exited $LASTEXITCODE" }
      }).AddArgument((Join-Path (Split-Path $bootstrap) 'runtime-process.ps1')).AddArgument($probe).AddArgument($base)
      $runs += @{ Shell=$ps; Task=$ps.BeginInvoke(); Base=$base }
      $timer = [Diagnostics.Stopwatch]::StartNew()
      while (![IO.File]::Exists((Get-NativeIoPath "$base.ready"))) {
        if ($runs[-1].Task.IsCompleted) { $ps.EndInvoke($runs[-1].Task); throw 'Child exited before ready' }
        if ($timer.Elapsed.TotalSeconds -gt 30) { throw 'Child readiness timeout' }
        Start-Sleep -Milliseconds 20
      }
    }
    $a = $runs[0]
    $outputPath = [IO.File]::ReadAllText((Get-NativeIoPath "$($a.Base).ready"))
    [IO.File]::WriteAllText((Get-NativeIoPath "$($a.Base).release"),'')
    $a.Shell.EndInvoke($a.Task)
    if ($runs[1].Task.IsCompleted) { throw 'B exited before the exclusive-open checks' }
    [IO.File]::Open((Get-NativeIoPath "$($a.Base).err"),'Open','ReadWrite','None').Dispose()
    # DeleteOnClose removes stdout. Exclusive CreateNew also detects a pending deletion.
    [IO.File]::Open((Get-NativeIoPath $outputPath),'CreateNew','ReadWrite','None').Dispose()
    [IO.File]::Delete((Get-NativeIoPath $outputPath))
    $sentinel.Dispose()
    [IO.File]::Open((Get-NativeIoPath $unrelated),'Open','ReadWrite','None').Dispose()
  } finally {
    $sentinel.Dispose()
    foreach ($run in $runs) { [IO.File]::WriteAllText((Get-NativeIoPath "$($run.Base).release"),'') }
    foreach ($run in $runs) {
      try { if ($run -ne $runs[0] -or !$run.Task.IsCompleted) { $run.Shell.EndInvoke($run.Task) } }
      finally { $run.Shell.Dispose() }
    }
  }
  Write-Output 'PASS concurrent runspaces and unrelated inheritable file'
  foreach ($length in @(0,371)) {
    $env:Z2O_HOME = Join-Path $scratch 'probe-home'
    if ($length) { $env:Z2O_HOME = New-PaddedPath $env:Z2O_HOME $length }
    $probeArgs = @{ Version=$version; SkillRoot=$providerDir; LocalAsset=$probe; LocalExpectedSha=(Get-FileHash $probe).Hash }
    $errFile = Join-Path $shortRoot 'probe.err'
    $out = & $bootstrap @probeArgs -Run @('args') 2> $errFile
    if ($LASTEXITCODE -ne 37 -or $out -cne 'stdout' -or (Get-Content $errFile -Raw) -cne "STDERR_MARKER`r`n") {
      throw 'Redirected stderr text, stdout or exit code mismatch'
    }
    $expectedErrors = ('e' * 131072) + [Environment]::NewLine
    $bulk = & $bootstrap @probeArgs -Run @('bulk') 2> $errFile
    if ($LASTEXITCODE -or $bulk -cne ('o' * 131072) -or (Get-Content $errFile -Raw) -cne $expectedErrors) {
      throw 'Large stderr line changed during redirection'
    }
    $bulk = & $bootstrap @probeArgs -Run @('bulk') -StderrFile $errFile
    if ($LASTEXITCODE -or $bulk -cne ('o' * 131072) -or [IO.File]::ReadAllText((Get-NativeIoPath $errFile)) -cne $expectedErrors) {
      throw 'Large stdout or raw stderr file mismatch'
    }
    $merged = @(& $bootstrap @probeArgs -Run @('args') 2>&1)
    if ($LASTEXITCODE -ne 37 -or $merged.Count -ne 2 -or $merged -cnotcontains 'stdout' -or
        [string]$merged[0] -cne 'STDERR_MARKER' -or $Error[0].Exception.Message -cne 'STDERR_MARKER') {
      throw 'Merged stderr or error history mismatch'
    }
    $empty = & $bootstrap @probeArgs -Run @('')
    if ($empty -cne 'empty' -or $LASTEXITCODE) { throw 'Single empty argument lost' }
    $one = & $bootstrap @probeArgs -Run @($null)
    if ($LASTEXITCODE -or $one -cne 'empty') { throw 'Null array element lost' }
    $two = & $bootstrap @probeArgs -Run @($null,'')
    if ($LASTEXITCODE -or $two -cne 'empty,empty') { throw 'Null and empty array elements lost' }
    foreach ($argv in @(@(),$null)) {
      $zero = & $bootstrap @probeArgs -Run $argv
      if ($LASTEXITCODE -or $zero -cne 'zero') { throw 'Expected zero arguments' }
    }
    if (!$length) {
      $marker = Join-Path $shortRoot 'read-marker'
      $readArgs = @('read',$marker)
      $explicit = @{ InputText='xyz' }
      foreach ($case in @(
        @{ Call={ & $bootstrap @probeArgs -Run $readArgs }; Size=0 },
        @{ Call={ & $bootstrap @probeArgs -Run $readArgs @explicit }; Size=3 },
        @{ Call={ 'abc' | & $bootstrap @probeArgs -Run $readArgs }; Size=3 },
        @{ Call={ @() | & $bootstrap @probeArgs -Run $readArgs @explicit }; Size=3 },
        @{ Call={ $() | & $bootstrap @probeArgs -Run $readArgs @explicit }; Size=3 },
        @{ Call={ $null | & $bootstrap @probeArgs -Run $readArgs @explicit }; Size=3 },
        @{ Call={ @($null) | & $bootstrap @probeArgs -Run $readArgs @explicit }; Size=3 }
      )) {
        $actual = @(& $case.Call 2>&1)
        if ($LASTEXITCODE -ne 0 -or $actual.Count -ne 1 -or $actual[0] -is [Management.Automation.ErrorRecord] -or
            $actual[0] -cne [string]$case.Size -or [IO.File]::ReadAllText((Get-NativeIoPath $marker)) -cne [string]$case.Size) {
          throw "Input selection failed for $($case.Call): $actual"
        }
        [IO.File]::Delete((Get-NativeIoPath $marker))
      }
      foreach ($action in 'Continue','Stop') {
        $global:LASTEXITCODE = 0
        $failure = $null
        try { 'abc' | & $bootstrap @probeArgs -Run $readArgs @explicit -ErrorAction $action 2>&1 }
        catch { $failure = $_ }
        if ($LASTEXITCODE -ne 1 -or $failure.Exception.Message -cne 'Cannot combine -InputText with non-null pipeline input.' -or
            [IO.File]::Exists((Get-NativeIoPath $marker))) { throw "Input conflict failed under $action" }
      }
      # Give a fresh PowerShell real OS stdin while independently selecting the pipeline shape.
      $command = @"
`$ErrorActionPreference = 'Stop'
`$ProgressPreference = 'SilentlyContinue'
function Start-Process {}
function curl.exe { throw 'Unexpected network request' }
`$bootstrap = '$($bootstrap.Replace("'","''"))'
`$options = @{Version='$version'; SkillRoot='$($providerDir.Replace("'","''"))'; LocalAsset='$($probe.Replace("'","''"))'; LocalExpectedSha='$($probeArgs.LocalExpectedSha)'; Run=@('read')}
@() | & `$bootstrap @options
`$null | & `$bootstrap @options
`$() | & `$bootstrap @options
@(`$null) | & `$bootstrap @options
& `$bootstrap @options
'abc' | & `$bootstrap @options
"@
      $childScript = Join-Path $shortRoot 'stdin-child.ps1'
      [IO.File]::WriteAllText((Get-NativeIoPath $childScript), $command, [Text.UTF8Encoding]::new($true))
      $sizes = @('inherited sentinel' | & (Get-Process -Id $PID).Path -NoProfile -NonInteractive -ExecutionPolicy Bypass -OutputFormat Text -File $childScript)
      if ($LASTEXITCODE -or ($sizes -join ',') -cne '0,0,0,0,0,3') { throw "stdin byte lengths: $sizes" }
      Write-Output 'PASS host stdin sentinel and pipeline shapes'
    }
    . (Join-Path (Split-Path -Parent $bootstrap) 'runtime-process.ps1')
    if ((ConvertTo-Z2oTimeout 2147483) -ne 2147483) { throw 'Maximum integer timeout rejected' }
    try { Invoke-Z2oExecutable $probe @('args') -Seconds 1.5; throw 'Internal launcher accepted fractional seconds' }
    catch { if ($_.Exception.Message -notlike 'TimeoutSeconds must be an integer*') { throw } }
    foreach ($value in @(1.5,0,-1,2147484,"2`n",'1.0',' 2 ','2e0','+3','0x2')) {
      try { & $bootstrap @probeArgs -TimeoutSeconds $value; throw 'Accepted invalid timeout' }
      catch { if ($_.Exception.Message -notlike 'TimeoutSeconds must be an integer*') { throw } }
    }
    # A short deadline tests the primary process alone. No readiness marker is required.
    for ($round = 1; $round -le $TimeoutRounds; $round++) {
      $timer = [Diagnostics.Stopwatch]::StartNew()
      try { Invoke-Z2oExecutable $probe @('sleep') -Seconds 1; throw 'Sleeping probe returned' }
      catch { if ($_.Exception.GetBaseException() -isnot [TimeoutException]) { throw } }
      if (Get-Process -Name probe -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $probe }) {
        throw 'Primary probe survived timeout'
      }
      Write-Output "TIME short total=$($timer.ElapsedMilliseconds)"
    }
    # Allow ten seconds for cleanup testing and require a live descendant within eight.
    $cases = @('spawn') * $TimeoutRounds + @('retain')
    if (!$length) { $cases += @('late-handle','stale-marker') }
    foreach ($case in $cases) {
      $mode = if ($case -eq 'late-handle') { 'spawn' } else { $case }
      $nonce = [guid]::NewGuid().ToString('N')
      $pidFile = Join-Path $shortRoot "$mode-$nonce.pid"
      $previousNonce = $env:Z2O_TEST_NONCE
      $env:Z2O_TEST_NONCE = $nonce
      $ready = $null
      $previousProcess = $null
      try {
        if ($case -eq 'stale-marker') {
          $brief = [Diagnostics.ProcessStartInfo]::new($probe, 'brief')
          $brief.UseShellExecute = $false
          $brief.CreateNoWindow = $true
          $previousProcess = [Diagnostics.Process]::Start($brief)
          [IO.File]::WriteAllText($pidFile, "$($previousProcess.Id) $([guid]::NewGuid().ToString('N'))")
        }
        # Observe a readable PID while the timed invocation is still in progress.
        $shell = [PowerShell]::Create()
        try {
          $null = $shell.AddScript({
            param($bootstrap,$options,$mode,$pidFile)
            $ErrorActionPreference = 'Stop'
            function Start-Process {}
            function curl.exe { throw 'Unexpected network request' }
            if ($mode -eq 'stale-marker') { return 'no descendant' }
            $deadline = if ($mode -eq 'spawn') { 10 } else { 15 }
            try { & $bootstrap @options -Run @($mode,$pidFile) -TimeoutSeconds $deadline }
            catch { if ($mode -eq 'spawn' -and $_.Exception.GetBaseException() -is [TimeoutException]) { return 'timeout' }; throw }
          }).AddArgument($bootstrap).AddArgument($probeArgs).AddArgument($mode).AddArgument($pidFile)
          $started = [DateTime]::UtcNow
          $timer = [Diagnostics.Stopwatch]::StartNew()
          $task = $shell.BeginInvoke()
          $childId = 0
          do {
            try {
              $marker = [IO.File]::ReadAllText((Get-NativeIoPath $pidFile))
              if ($marker -cmatch "^([0-9]+) $nonce\z") { $childId = [int]$Matches[1] }
            } catch [IO.IOException] {}
            if ($childId -gt 0) { break }
            if ($task.IsCompleted) {
              try { $result = $shell.EndInvoke($task) } catch { throw "EndInvoke failed before descendant readiness ($mode): $_" }
              throw "Invocation ended before descendant readiness ($mode, $($timer.ElapsedMilliseconds) ms, result=$result)"
            }
            if ($timer.Elapsed.TotalSeconds -ge 8) { throw "Descendant readiness exceeded 8000 ms ($mode, PID file $pidFile)" }
            Start-Sleep -Milliseconds 10
          } while ($true)
          if ($case -eq 'late-handle') { Start-Sleep -Milliseconds 8100 }
          $candidate = Get-Process -Id $childId -ErrorAction Stop
          try {
            $null = $candidate.Handle
            if ($candidate.StartTime.ToUniversalTime() -lt $started -or $candidate.HasExited) {
              throw "Invalid descendant at readiness ($mode, PID $childId)"
            }
            $ready = $candidate
          } finally { if (!$ready) { $candidate.Dispose() } }
          $readyMs = $timer.ElapsedMilliseconds
          if ($readyMs -ge 8000) { throw "Descendant readiness exceeded 8000 ms ($mode, PID $childId, elapsed $readyMs ms)" }
          try { $result = $shell.EndInvoke($task) } catch { throw "EndInvoke failed after descendant readiness ($mode): $_" }
          if ($mode -eq 'spawn') {
            if (!$ready.WaitForExit(5000)) { throw 'Ready descendant survived timeout' }
            Write-Output "TIME spawn ready=$readyMs total=$($timer.ElapsedMilliseconds)"
          }
          if ($mode -eq 'spawn' -and ($result -join '') -cne 'timeout') { throw 'Launcher did not report timeout' }
        } finally { $shell.Dispose() }
        if ($case -in 'late-handle','stale-marker') { throw "Unexpected readiness success ($case)" }
        if ($mode -eq 'retain' -and $ready.HasExited) {
          throw 'Normally returned process lost its descendant'
        }
        [IO.File]::Open((Get-NativeIoPath "\\?\$env:Z2O_HOME\.z2o\locks\$version\$target\runtime.lock"), 'Open','ReadWrite','None').Dispose()
      } catch {
        $message = $_.Exception.Message
        if (($case -eq 'late-handle' -and $message -like 'Descendant readiness exceeded 8000 ms (spawn, PID *, elapsed *') -or
            ($case -eq 'stale-marker' -and $message -like 'Invocation ended before descendant readiness (stale-marker,*')) {
          Write-Output "PASS $case rejected: $message"
        } else { throw }
      } finally {
        if ($previousProcess) { $previousProcess.WaitForExit(); $previousProcess.Dispose() }
        $env:Z2O_TEST_NONCE = $previousNonce
        if ([IO.File]::Exists((Get-NativeIoPath $pidFile))) {
          if ($ready -and !$ready.HasExited) { $ready.Kill() }
          if ($ready) { $ready.Dispose() }
          [IO.File]::Delete((Get-NativeIoPath $pidFile))
        }
      }
    }
    Write-Output "PASS run probes home=$($env:Z2O_HOME.Length)"
  }
  function Assert-RejectedLink($link, $hexTag) {
    $env:Z2O_HOME = $link
    try { & $bootstrap @argsForInstall; throw "Accepted link $link" }
    catch { if ($_.Exception.Message -ne "Refusing reparse directory: $link ($hexTag)") { throw } }
  }
  Assert-RejectedLink $junction '0xA0000003'
  try { New-Item -ItemType SymbolicLink -Path $symlink -Target $homePath -ErrorAction Stop | Out-Null }
  catch {
    if ($_.FullyQualifiedErrorId -notmatch '^NewItemSymbolicLinkElevationRequired,' -and ($_.Exception.HResult -band 0xffff) -ne 1314) { throw }
    Write-Output 'SKIP directory symlink creation requires additional privileges'
  }
  if ([IO.Directory]::Exists((Get-NativeIoPath $symlink))) { Assert-RejectedLink $symlink '0xA000000C' }
  Write-Output "PASS PowerShell $($PSVersionTable.PSVersion) tag policy, offline install, repair and link checks"
} finally {
  $env:Z2O_HOME = $previousHome
  $env:Z2O_NETWORK_REGION = $previousRegion
  if ([IO.Directory]::Exists((Get-NativeIoPath $symlink))) { [IO.Directory]::Delete((Get-NativeIoPath $symlink)) }
  if ([IO.Directory]::Exists((Get-NativeIoPath $junction))) { [IO.Directory]::Delete((Get-NativeIoPath $junction)) }
  if ([IO.Path]::GetDirectoryName($shortRoot) -ne [IO.Path]::GetTempPath().TrimEnd('\')) { throw "Unexpected scratch path $shortRoot" }
  Remove-Item -LiteralPath (Get-NativeIoPath $shortRoot) -Recurse -Force
  $resolved = (Get-Item -LiteralPath $scratch).FullName
  if ((Split-Path -Parent $resolved) -ne $parent) { throw "Unexpected cleanup path $resolved" }
  # Windows may briefly retain the just-executed image after the process exits.
  for ($attempt = 0; ; $attempt++) {
    try { Remove-Item -LiteralPath ('\\?\' + $resolved) -Recurse -Force; break }
    catch [UnauthorizedAccessException] {
      if ($attempt -ge 9) { throw }
      Start-Sleep -Milliseconds 300
    }
  }
}
