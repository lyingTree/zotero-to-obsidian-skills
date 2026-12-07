#requires -Version 7.0
<#
.SYNOPSIS
  Run one z2o paper stage through an exclusive request/result pair.

.DESCRIPTION
  Wraps the registered operations used by one paper workflow:
    preflight -> prepare -> crop -> check -> publish

  Preflight allocates a paper workspace under <ProjectRoot>/.z2o_work
  after identifying the Zotero item. Each
  invocation records its receipts in a unique subdirectory of that workspace,
  writes the exact request JSON, runs `z2o invoke --output result.json`, and
  never reads an earlier stage result implicitly. A failing request stops the
  stage and exits non-zero with the stderr tail.

  -Runtime must be the executable returned by ensure-runtime.ps1; the script
  checks `--version` first.

.PARAMETER Stage
  preflight | prepare | crop | finish | check | publish

.PARAMETER Runtime
  Path to the validated z2o executable.

.PARAMETER WorkDir
  Run directory under the project .z2o_work, outside the Vault. Required for every
  stage except preflight.

.PARAMETER InputFile
  JSON object with stage input:

  prepare: {"pdf_path":"...","tex_target":"...","glossary_path":"...",
            "expected_pdf_sha256":"...","dpi":150,"render_pages":"auto"}
  crop:    {"pdf_path":"...","prepare_result":"<prepare result.json>",
            "overwrite":true}
  check:   {"candidate_path":"...","prepare_result":"<prepare result.json>",
            "strip_display_trailing_punctuation":true,"convert_markdown_tables":true}
  publish: {"prepare_result":"<prepare result.json>","vault_root":"...",
            "candidate_path":"...","literature_relative":"...",
            "assets_relative":"...","note_relative":"...","backup_root":"...",
            "asset_source_dir":"...","acceptance_receipt":"<check result.json>"}

.PARAMETER Authorized
  Explicit human authorization for publish; publish fails without it.

.OUTPUTS
  JSON: stage, status, run_id, elapsed_ms, runtime_version, request_path(s),
  result_path(s), summary.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('preflight','prepare','crop','check','publish','finish','start-translation','link-bibliography','verify-pair')][string]$Stage,
    [Parameter(Mandatory)][string]$Runtime,
    [string]$WorkDir,
    [string]$ProjectRoot = (Get-Location).ProviderPath,
    [string]$InputFile,
    [switch]$Authorized
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Write-JsonFile([string]$Path, $Value) {
    $json = $Value | ConvertTo-Json -Depth 40
    [IO.File]::WriteAllText($Path, $json + "`n", [Text.UTF8Encoding]::new($false))
}

function Read-Json([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "JSON file not found: $Path" }
    $text = [IO.File]::ReadAllText($Path)
    if ([string]::IsNullOrWhiteSpace($text)) { return [ordered]@{} }
    $value = $text | ConvertFrom-Json -AsHashtable
    if ($value -isnot [System.Collections.IDictionary]) { throw "Expected a JSON object: $Path" }
    return $value
}

function Get-Field($Table, [string]$Name) {
    if ($null -eq $Table) { return $null }
    if ($Table -is [System.Collections.IDictionary] -and $Table.Contains($Name)) { return $Table[$Name] }
    return $null
}

function Get-RegionSignature($Region) {
    $bbox = @((Get-Field $Region 'bbox') | ForEach-Object { ([double]$_).ToString('R', [Globalization.CultureInfo]::InvariantCulture) })
    $parts = @(
        [string](Get-Field $Region 'label'),
        [string](Get-Field $Region 'page_number'),
        ($bbox -join ','),
        [string](Get-Field $Region 'dpi'),
        [string](Get-Field $Region 'destination'),
        [string](Get-Field $Region 'transparent'),
        [string](Get-Field $Region 'auto_trim'),
        [string](Get-Field $Region 'margin_pt')
    )
    return ($parts -join '|')
}

function Stop-Stage([string]$Message) {
    $payload = [ordered]@{ stage = $Stage; status = 'error'; error = $Message }
    if ($script:StageFailure) {
        $payload.code = $script:StageFailure.code
        $payload.detail = $script:StageFailure.detail
    }
    if ($script:RunMeta) {
        $payload.run_id = $script:RunMeta.run_id
        $payload.requests = @($script:RunMeta.requests | ForEach-Object { $_.request_path })
        $payload.results = @($script:RunMeta.requests | ForEach-Object { $_.result_path })
    }
    $payload | ConvertTo-Json -Depth 16
    exit 1
}

$stageClock = [Diagnostics.Stopwatch]::StartNew()
try {
    $runtimePath = (Resolve-Path -LiteralPath $Runtime).Path
    $longWindowsPath = $IsWindows -and $runtimePath.Length -ge 260
    if ($longWindowsPath) {
        . (Join-Path $PSScriptRoot 'runtime-process.ps1')
        $versionText = (Invoke-Z2oExecutable $runtimePath @('--version') -Quiet).Trim()
    } else {
        $versionText = (& $runtimePath --version 2>$null | Out-String).Trim()
    }
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($versionText)) {
        throw "Runtime --version failed: $runtimePath"
    }
    $version = $versionText | ConvertFrom-Json
    if ($version.engine -ne 'rust' -or [string]::IsNullOrWhiteSpace([string]$version.version)) {
        throw "Not a z2o runtime: $runtimePath ($versionText)"
    }

    $input = if ($InputFile) { Read-Json (Resolve-Path -LiteralPath $InputFile).Path } else { [ordered]@{} }

    if ($Stage -ne 'preflight') {
        if ([string]::IsNullOrWhiteSpace($WorkDir)) { throw "-WorkDir is required for stage '$Stage'" }
        if (-not (Test-Path -LiteralPath $WorkDir -PathType Container)) { throw "WorkDir not found: $WorkDir" }
    }
    $workRoot = if ($WorkDir) { (Resolve-Path -LiteralPath $WorkDir).Path } else { $null }

    $runId = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmssfff', [Globalization.CultureInfo]::InvariantCulture) +
        '-' + ([guid]::NewGuid().ToString('N').Substring(0, 12))
    $project = (Resolve-Path -LiteralPath $ProjectRoot).ProviderPath
    $preflightRequest = $null
    $preflightResponse = $null
    $preflightElapsed = 0
    $workspaceArgs = $null
    if ($Stage -eq 'preflight') {
        $kwargs = [ordered]@{ create_work_dirs = $false }
        foreach ($key in 'skill_root','query','item_key','zotero_storage_dir') {
            $value = Get-Field $input $key
            if ($null -ne $value) { $kwargs[$key] = $value }
        }
        $preflightRequest = [ordered]@{
            schema_version = 1; operation = 'user_profile.preflight'; args = @(); kwargs = $kwargs
        }
    }
    if ($Stage -eq 'preflight' -and -not $workRoot) {
        $operationClock = [Diagnostics.Stopwatch]::StartNew()
        $requestJson = $preflightRequest | ConvertTo-Json -Depth 40
        $diagnostics = [IO.Path]::GetTempFileName()
        try {
            $response = if ($longWindowsPath) {
                Invoke-Z2oExecutable $runtimePath @('invoke', '-') -InputText $requestJson -StderrFile $diagnostics
            } else {
                $requestJson | & $runtimePath invoke - 2> $diagnostics
            }
            if ($LASTEXITCODE -ne 0) {
                $tail = (Get-Content -LiteralPath $diagnostics -Tail 14) -join "`n"
                throw "z2o preflight failed with exit $LASTEXITCODE`n$tail"
            }
            $preflightDiagnostics = [IO.File]::ReadAllBytes($diagnostics)
        } finally {
            Remove-Item -LiteralPath $diagnostics
        }
        $preflightResponse = ($response | Out-String) | ConvertFrom-Json -AsHashtable
        $preflightElapsed = [int]$operationClock.ElapsedMilliseconds
        $inspection = Get-Field (Get-Field $preflightResponse 'result') 'item_inspection'
        $naming = Get-Field (Get-Field $preflightResponse 'result') 'naming_plan'
        if (Get-Field $inspection 'item_key') {
            $workspaceArgs = @('stage', 'workspace', $project, $runId, '--paper',
                [string](Get-Field $naming 'year_token'), [string](Get-Field $naming 'attachment_first_author'),
                [string](Get-Field $naming 'title_bucket'))
        }
    } else {
        $workspaceArgs = @('stage', 'workspace', $project, "$runId-$Stage", $workRoot)
    }
    $runRoot = $null
    if ($workspaceArgs) {
        $workspace = if ($longWindowsPath) { Invoke-Z2oExecutable $runtimePath $workspaceArgs } else { & $runtimePath @workspaceArgs }
        if ($LASTEXITCODE -ne 0) { throw "Cannot allocate stage workspace under $project" }
        $workspace = $workspace | ConvertFrom-Json -AsHashtable
        $workRoot = [string](Get-Field $workspace 'work_dir')
        $runRoot = [string](Get-Field $workspace 'stage_dir')
        if (-not $workRoot -or -not $runRoot) { throw 'Runtime returned incomplete workspace paths' }
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($runRoot)) | Out-Null
        New-Item -ItemType Directory -Path $runRoot | Out-Null
    }

    if ($Stage -eq 'finish') {
        if (-not $Authorized) { throw 'finish requires explicit -Authorized' }
        $checkInput = $InputFile
        $linked = $null
        if ((Get-Field $input 'link_bibliography') -eq $true) {
            $linked = (& $PSCommandPath -Stage link-bibliography -Runtime $runtimePath -ProjectRoot $project -WorkDir $workRoot -InputFile $InputFile | Out-String) | ConvertFrom-Json
            if ($LASTEXITCODE -ne 0 -or $linked.status -ne 'ok' -or -not $linked.summary.linked_candidate.path) {
                $script:StageFailure = @{ code='LINK_BLOCKED'; detail=$linked }
                throw 'Use the bibliography result to locate and repair the blocker before retrying finish.'
            }
            $input['candidate_path'] = $linked.summary.linked_candidate.path
            $checkInput = Join-Path $runRoot 'check-input.json'
            Write-JsonFile $checkInput $input
        }
        $checked = (& $PSCommandPath -Stage check -Runtime $runtimePath -ProjectRoot $project -WorkDir $workRoot -InputFile $checkInput | Out-String) | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or $checked.summary.mechanical_status -ne 'pass' -or
            -not $checked.summary.candidate_written) {
            $script:StageFailure = @{ code='CHECK_BLOCKED'; detail=$checked }
            throw 'Use the check result to locate and repair the blocker before retrying finish.'
        }
        $input['candidate_path'] = $checked.summary.candidate
        $input['acceptance_receipt'] = $checked.summary.receipt
        if (-not $input['candidate_path'] -or -not $input['acceptance_receipt']) { throw 'check returned incomplete publication bindings' }
        $publishInput = Join-Path $runRoot 'publish-input.json'
        Write-JsonFile $publishInput $input
        $published = (& $PSCommandPath -Stage publish -Runtime $runtimePath -ProjectRoot $project -WorkDir $workRoot -InputFile $publishInput -Authorized | Out-String) | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or $published.summary.status -ne 'verified_file_write') {
            $script:StageFailure = @{ code='PUBLISH_BLOCKED'; detail=$published }
            throw 'Review the publish result and verify the target state before retrying finish.'
        }
        $pair = $null
        if ((Get-Field $input 'publication_role') -eq 'translated_note') {
            $pairInput = Join-Path $runRoot 'pair-input.json'
            Write-JsonFile $pairInput ([ordered]@{
                vault_root = Get-Field $input 'vault_root'
                source_publication = Get-Field $input 'source_publication'
                translation_publication = $published.summary.publication_receipt
            })
            $pair = (& $PSCommandPath -Stage verify-pair -Runtime $runtimePath -ProjectRoot $project -WorkDir $workRoot -InputFile $pairInput | Out-String) | ConvertFrom-Json
            if ($LASTEXITCODE -ne 0 -or $pair.summary.status -ne 'verified') {
                $script:StageFailure = @{ code='PAIR_READBACK_FAILED'; detail=$pair; publish=$published; pair_input=$pairInput }
                throw 'The translation was written. Inspect the verification result and use verify-pair with the existing receipts.'
            }
        }
        $result = [ordered]@{ stage='finish'; status='ok'; elapsed_ms=[int]$stageClock.ElapsedMilliseconds; run_id=$runId; work_dir=$workRoot; stage_dir=$runRoot; check=$checked; publish=$published; summary=$published.summary }
        if ($pair) { $result['pair'] = $pair }
        if ($linked) { $result['links'] = $linked }
        $result | ConvertTo-Json -Depth 24
        exit 0
    }

    $requests = [System.Collections.Generic.List[object]]::new()

    function New-Request([string]$Suffix, [string]$Operation, $Arguments, $Kwargs) {
        $requests.Add([pscustomobject]@{ suffix = $Suffix; request = [ordered]@{
            schema_version = 1; operation = $Operation; args = @($Arguments); kwargs = $Kwargs
        } })
    }

    switch ($Stage) {
        'preflight' {
            if ($preflightResponse) {
                if ($runRoot) {
                    $reqPath = Join-Path $runRoot 'request-preflight.json'
                    $resPath = Join-Path $runRoot 'result-preflight.json'
                    Write-JsonFile $reqPath $preflightRequest
                    Write-JsonFile $resPath $preflightResponse
                    [IO.File]::WriteAllBytes((Join-Path $runRoot 'stderr-preflight.log'), $preflightDiagnostics)
                }
            } else {
                New-Request 'preflight' $preflightRequest.operation @() $preflightRequest.kwargs
            }
        }
        'verify-pair' {
            foreach ($required in 'vault_root','source_publication','translation_publication') {
                if (-not (Get-Field $input $required)) { throw "verify-pair requires $required" }
            }
            New-Request 'pair' 'vault_publish.verify_bilingual_pair' @(
                (Get-Field $input 'vault_root'), (Get-Field $input 'source_publication'),
                (Get-Field $input 'translation_publication')
            ) @{}
        }
        'link-bibliography' {
            $references = [string](Get-Field $input 'references_path')
            $candidate = [string](Get-Field $input 'candidate_path')
            $vault = [string](Get-Field $input 'vault_root')
            if (-not $candidate -or -not $vault) {
                throw 'link-bibliography requires candidate_path and the selected vault_root'
            }
            $referenceInput = if ($references) { $references } else { $null }
            New-Request 'links' 'vault_library.match_zotero_catalogs' (,$referenceInput) @{
                candidate_path = $candidate
                vault_root = $vault
                publication_role = (Get-Field $input 'publication_role')
                cache_directory = (Join-Path $project '.z2o_work/cache/zotero')
                linked_output_path = (Join-Path $runRoot 'linked.md')
                output_path = (Join-Path $runRoot 'bibliography-zotero-matches.json')
            }
        }
        'prepare' {
            if ([string]::IsNullOrWhiteSpace([string](Get-Field $input 'pdf_path')) -and
                [string]::IsNullOrWhiteSpace([string](Get-Field $input 'tex_target'))) {
                throw "prepare requires pdf_path and/or tex_target"
            }
            $kwargs = [ordered]@{ compact = $true; render_pages = 'auto' }
            foreach ($key in 'pdf_path','tex_target','glossary_path','expected_pdf_sha256','dpi','render_pages','arxiv_timeout_seconds','render_crops') {
                $value = Get-Field $input $key
                if ($null -ne $value) { $kwargs[$key] = $value }
            }
            New-Request 'prepare' 'prepare_source_inventory.prepare_paper' @($workRoot) $kwargs
        }
        'crop' {
            $pdfPath = [string](Get-Field $input 'pdf_path')
            if ([string]::IsNullOrWhiteSpace($pdfPath)) { throw "crop requires pdf_path (the compact prepare result does not carry it)" }
            if (-not (Test-Path -LiteralPath $pdfPath -PathType Leaf)) { throw "PDF not found: $pdfPath" }
            $preparePath = [string](Get-Field $input 'prepare_result')
            if ([string]::IsNullOrWhiteSpace($preparePath)) { throw "crop requires prepare_result (prepare result.json path)" }
            $prepared = Read-Json (Resolve-Path -LiteralPath $preparePath).Path
            $inner = Get-Field $prepared 'result'
            if ($null -ne $inner -and $inner -is [System.Collections.IDictionary]) { $prepared = $inner }

            # Bind the input PDF to the prepare evidence before rendering. The
            # compact prepare result omits the source path/hash, so the receipt
            # (itself hash-bound) is the authority; an unbound input must never
            # produce crops under the prepare's provenance.
            $receiptBinding = Get-Field $prepared 'receipt'
            $receiptPath = [string](Get-Field $receiptBinding 'path')
            $receiptSha = [string](Get-Field $receiptBinding 'sha256')
            if ([string]::IsNullOrWhiteSpace($receiptPath) -and $receiptBinding -is [string]) {
                $receiptPath = [string]$receiptBinding
            }
            if ([string]::IsNullOrWhiteSpace($receiptPath) -or -not (Test-Path -LiteralPath $receiptPath -PathType Leaf)) {
                throw "prepare result has no usable receipt binding; rerun prepare before crop"
            }
            if ([string]::IsNullOrWhiteSpace($receiptSha)) {
                throw "prepare receipt binding has no sha256: $receiptPath"
            }
            $actualReceiptSha = (Get-FileHash -LiteralPath $receiptPath -Algorithm SHA256).Hash
            if ($actualReceiptSha -ne $receiptSha) {
                throw "prepare receipt SHA-256 mismatch: $receiptPath (declared $receiptSha, actual $actualReceiptSha)"
            }
            $receipt = Read-Json (Resolve-Path -LiteralPath $receiptPath).Path
            $sourceFile = Get-Field (Get-Field $receipt 'pdf_layout') 'source_file'
            $boundPdfSha = [string](Get-Field $sourceFile 'sha256')
            if ([string]::IsNullOrWhiteSpace($boundPdfSha)) {
                throw "prepare receipt has no source PDF binding: $receiptPath"
            }
            $actualPdfSha = (Get-FileHash -LiteralPath $pdfPath -Algorithm SHA256).Hash
            if ($actualPdfSha -ne $boundPdfSha) {
                throw "Source PDF SHA-256 differs from the prepare binding: $pdfPath (bound $boundPdfSha, actual $actualPdfSha)"
            }
            $expectedInput = [string](Get-Field $input 'expected_source_sha256')
            if (-not [string]::IsNullOrWhiteSpace($expectedInput) -and $expectedInput -ne $actualPdfSha) {
                throw "expected_source_sha256 differs from the input PDF: $pdfPath (expected $expectedInput, actual $actualPdfSha)"
            }

            $batches = @(Get-Field $prepared 'crop_batches')
            if ($batches.Count -eq 0) { throw "prepare result contains no crop_batches" }
            if ($batches.Count -gt 16) { throw "Unexpected crop_batches count: $($batches.Count)" }

            $sheetBase = [string](Get-Field $prepared 'crop_contact_sheet_destination')
            $batchSets = [System.Collections.Generic.List[object]]::new()
            $batchSignatures = [System.Collections.Generic.List[string]]::new()
            for ($i = 0; $i -lt $batches.Count; $i++) {
                $batchFile = [string](Get-Field $batches[$i] 'path')
                $declaredSha = [string](Get-Field $batches[$i] 'sha256')
                if ([string]::IsNullOrWhiteSpace($batchFile) -or -not (Test-Path -LiteralPath $batchFile -PathType Leaf)) {
                    throw "crop batch file not found: $batchFile"
                }
                if ([string]::IsNullOrWhiteSpace($declaredSha)) {
                    throw "crop batch binding has no sha256: $batchFile"
                }
                $actualSha = (Get-FileHash -LiteralPath $batchFile -Algorithm SHA256).Hash
                if ($actualSha -ne $declaredSha) {
                    throw "crop batch SHA-256 mismatch: $batchFile (declared $declaredSha, actual $actualSha)"
                }
                $regions = @([IO.File]::ReadAllText($batchFile) | ConvertFrom-Json -AsHashtable)
                if ($regions.Count -eq 0) { throw "Empty crop batch: $batchFile" }
                if ($regions.Count -gt 32) { throw "Crop batch exceeds 32 regions: $batchFile ($($regions.Count))" }
                $batchSets.Add($regions)
                foreach ($region in $regions) { $batchSignatures.Add((Get-RegionSignature $region)) }
            }

            # The compact result only carries batch paths/hashes. Bind the
            # concatenated batch regions back to the hash-verified prepare
            # receipt so a swapped batch with a rewritten declared hash still
            # cannot change what is rendered.
            $receiptRegions = @(Get-Field $receipt 'crop_regions')
            if ($receiptRegions.Count -ne $batchSignatures.Count) {
                throw "crop batch region count differs from the prepare receipt (batches $($batchSignatures.Count), receipt $($receiptRegions.Count))"
            }
            for ($i = 0; $i -lt $receiptRegions.Count; $i++) {
                if ((Get-RegionSignature $receiptRegions[$i]) -ne $batchSignatures[$i]) {
                    throw "crop batch region $($i + 1) differs from the prepare receipt"
                }
            }

            for ($i = 0; $i -lt $batchSets.Count; $i++) {
                $regions = $batchSets[$i]
                $sheet = $sheetBase
                if ($batches.Count -gt 1) {
                    $sheet = Join-Path ([IO.Path]::GetDirectoryName($sheetBase)) `
                        ([IO.Path]::GetFileNameWithoutExtension($sheetBase) + "-batch$($i+1)" + [IO.Path]::GetExtension($sheetBase))
                }
                $kwargs = [ordered]@{ regions = $regions; contact_sheet_destination = $sheet; expected_source_sha256 = $actualPdfSha.ToLowerInvariant() }
                if ($batches.Count -gt 1) { $kwargs['contact_sheet_columns'] = 4 }
                $overwrite = Get-Field $input 'overwrite'
                $kwargs['overwrite'] = if ($null -ne $overwrite) { [bool]$overwrite } else { $true }
                $suffix = if ($batches.Count -gt 1) { "crop-$($i+1)" } else { 'crop' }
                New-Request $suffix 'pdf_image_objects.render_page_regions_batch' @($pdfPath) $kwargs
            }
        }
        'check' {
            $candidate = [string](Get-Field $input 'candidate_path')
            if ([string]::IsNullOrWhiteSpace($candidate)) { throw "check requires candidate_path" }
            if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) { throw "candidate_path not found: $candidate" }
            $preparePath = [string](Get-Field $input 'prepare_result')
            if ([string]::IsNullOrWhiteSpace($preparePath)) { throw "check requires prepare_result (prepare result.json path)" }
            $prepared = Read-Json (Resolve-Path -LiteralPath $preparePath).Path
            $inner = Get-Field $prepared 'result'
            if ($null -ne $inner -and $inner -is [System.Collections.IDictionary]) { $prepared = $inner }
            $texStructure = Get-Field $prepared 'tex_structure'
            $texStatus = [string](Get-Field $prepared 'tex_status')
            if ($null -ne $texStructure) {
                $texPath = [string](Get-Field $texStructure 'path')
                $texSha = [string](Get-Field $texStructure 'sha256')
                if ([string]::IsNullOrWhiteSpace($texPath) -or [string]::IsNullOrWhiteSpace($texSha)) {
                    throw "prepare result declares TeX structure but the binding is incomplete (path and sha256 required)"
                }
                if (-not (Test-Path -LiteralPath $texPath -PathType Leaf)) { throw "tex_structure path not found: $texPath" }
                $actualTexSha = (Get-FileHash -LiteralPath $texPath -Algorithm SHA256).Hash
                if ($actualTexSha -ne $texSha) { throw "tex_structure SHA-256 mismatch: $texPath (declared $texSha, actual $actualTexSha)" }
            } elseif (-not [string]::IsNullOrWhiteSpace($texStatus) -and $texStatus -notin @('not_arxiv','unavailable','none')) {
                throw "prepare result reports tex_status '$texStatus' but no tex_structure binding was returned"
            }

            $resourceRoot = if (Get-Field $input 'resource_root') { [string](Get-Field $input 'resource_root') } else { Join-Path $workRoot 'output/assets' }
            $normalized = if (Get-Field $input 'write_normalized_to') { [string](Get-Field $input 'write_normalized_to') } else { Join-Path $runRoot 'normalized.md' }
            $convert = Get-Field $input 'convert_markdown_tables'
            $strip = Get-Field $input 'strip_display_trailing_punctuation'
            $kwargs = [ordered]@{
                output_root = (Join-Path $workRoot 'work/check')
                resource_root = $resourceRoot
                write_normalized_to = $normalized
                preflight_resources = $true
                compact = $true
                force_lf = $true
                convert_markdown_tables = if ($null -ne $convert) { [bool]$convert } else { $true }
                strip_display_trailing_punctuation = if ($null -ne $strip) { [bool]$strip } else { $true }
                preserve_source_language = (Get-Field $input 'publication_role') -ne 'translated_note'
            }
            if ($kwargs.preserve_source_language -and (Get-Field $input 'source_title')) {
                $kwargs['source_title'] = [string](Get-Field $input 'source_title')
            }
            if ($null -ne $texStructure) {
                $kwargs['contract'] = [ordered]@{ schema_version = 1; tex_structure = $texStructure }
                $delivery = Get-Field $input 'section_delivery'
                if ($null -ne $delivery) { $kwargs['contract']['section_delivery'] = $delivery }
                $tables = Get-Field $input 'table_delivery'
                if ($null -ne $tables) { $kwargs['contract']['table_delivery'] = $tables }
            }
            if ((Get-Field $input 'publication_role') -eq 'translated_note') {
                $binding = Get-Field $input 'source_publication'
                if (-not $binding) { throw 'Translated candidate check requires the source publication receipt used to start translation.' }
                $kwargs['source_publication'] = $binding
                $kwargs['resource_root'] = [string](Get-Field $input 'vault_root')
            }
            New-Request 'check' 'note_pipeline.process_markdown' @($candidate) $kwargs
        }
        'start-translation' {
            $source = Get-Field $input 'source_publication'
            $vault = [string](Get-Field $input 'vault_root')
            if (-not $source -or -not $vault) { throw 'start-translation requires vault_root and source_publication' }
            New-Request 'start-translation' 'vault_publish.start_translation' @($vault) @{source_publication=$source}
        }
        'publish' {
            if (-not $Authorized) { throw "publish requires explicit -Authorized" }
            foreach ($required in 'vault_root','literature_relative','assets_relative','note_relative','candidate_path') {
                if ([string]::IsNullOrWhiteSpace([string](Get-Field $input $required))) { throw "publish requires $required" }
            }
            $candidate = [string](Get-Field $input 'candidate_path')
            if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) { throw "candidate_path not found: $candidate" }
            $vault = [string](Get-Field $input 'vault_root')
            $backup = if (Get-Field $input 'backup_root') { [string](Get-Field $input 'backup_root') } else { Join-Path $workRoot 'work/backups' }
            $resourceRoot = if (Get-Field $input 'resource_root') { [string](Get-Field $input 'resource_root') } else { Join-Path $workRoot 'output/assets' }
            $kwargs = [ordered]@{
                backup_root = $backup
                literature_relative = ([string](Get-Field $input 'literature_relative')).Replace('\','/')
                assets_relative = ([string](Get-Field $input 'assets_relative')).Replace('\','/')
                note_relative = ([string](Get-Field $input 'note_relative')).Replace('\','/')
                candidate_path = $candidate
                resource_root = $resourceRoot
                authorized = $true
                disambiguate_conflicts = $false
            }
            $acceptance = [string](Get-Field $input 'acceptance_receipt')
            if (-not [string]::IsNullOrWhiteSpace($acceptance)) {
                $acceptance = (Resolve-Path -LiteralPath $acceptance).Path
                $acceptanceDir = [IO.Path]::GetDirectoryName($acceptance)
                if (-not (Test-Path -LiteralPath (Join-Path $acceptanceDir 'acceptance.json') -PathType Leaf)) {
                    throw "acceptance_receipt is not a note-pipeline receipt (missing acceptance.json beside it): $acceptance"
                }
                $accepted = Get-Content -LiteralPath $acceptance -Raw | ConvertFrom-Json
                $acceptedSha = [string]$accepted.outputs.'normalized.md'.sha256
                $candidateSha = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash
                if (-not [string]::Equals($acceptedSha, $candidateSha, [StringComparison]::OrdinalIgnoreCase)) {
                    throw "acceptance_receipt was produced for a different candidate (accepted $acceptedSha, current $candidateSha); run check on the final candidate"
                }
                $kwargs['acceptance_receipt'] = $acceptance
            }
            $role = [string](Get-Field $input 'publication_role')
            if (-not $role) { $role = 'source_note' }
            if ($role -notin @('source_note','translated_note')) { throw 'Expected source_note or translated_note' }
            $kwargs['publication_role'] = $role
            foreach ($key in 'asset_source_dir','expected_existing_sha256','reuse_identical_assets','disambiguate_conflicts','report_output','source_publication','previous_publication') {
                $value = Get-Field $input $key
                if ($null -ne $value) { $kwargs[$key] = $value }
            }
            New-Request 'location' 'user_profile.preflight' @() @{ create_work_dirs = $false }
            New-Request 'publish' 'vault_publish.publish_standalone' @($vault) $kwargs
        }
    }

    $script:RunMeta = [pscustomobject]@{ run_id = $runId; requests = @() }
    $results = [ordered]@{}
    $totalMs = $preflightElapsed
    if ($preflightResponse) {
        $results['preflight'] = Get-Field $preflightResponse 'result'
        if ($runRoot) {
            $script:RunMeta.requests += [pscustomobject]@{ request_path = $reqPath; result_path = $resPath }
        }
    }
    foreach ($entry in $requests) {
        $reqPath = Join-Path $runRoot "request-$($entry.suffix).json"
        $resPath = Join-Path $runRoot "result-$($entry.suffix).json"
        $errPath = Join-Path $runRoot "stderr-$($entry.suffix).log"
        $outPath = Join-Path $runRoot "stdout-$($entry.suffix).log"
        if ($entry.suffix -eq 'publish') {
            $location = $results['location']
            $rootField = if ($entry.request.kwargs.publication_role -eq 'source_note') { 'source_relative' } else { 'translation_relative' }
            if ($location.note_root_selection.requires_user_confirmation -ne $false -or
                (Get-Field $location.note_root_selection $rootField) -cne $entry.request.kwargs.literature_relative) {
                throw 'Confirm and save both source and translated note roots for this vault before publishing.'
            }
            if ($location.asset_selection.requires_user_confirmation -ne $false -or
                $location.asset_selection.assets_relative -cne $entry.request.kwargs.assets_relative -or
                (Resolve-Path -LiteralPath $vault).Path -ne (Resolve-Path -LiteralPath $location.profile.paths.obsidian_vault_root).Path) {
                throw 'Confirm and save the attachment directory for this vault before publishing.'
            }
        }
        Write-JsonFile $reqPath $entry.request

        $operationClock = [Diagnostics.Stopwatch]::StartNew()
        $stdout = if ($longWindowsPath) {
            Invoke-Z2oExecutable $runtimePath @('invoke', $reqPath, '--output', $resPath) -StderrFile $errPath -Seconds 7200
        } else { & $runtimePath invoke $reqPath --output $resPath 2> $errPath }
        $code = $LASTEXITCODE
        $elapsed = [int]$operationClock.ElapsedMilliseconds
        $totalMs += $elapsed
        if ($null -ne $stdout) { [IO.File]::WriteAllText($outPath, ($stdout | Out-String)) }
        $script:RunMeta.requests += [pscustomobject]@{ request_path = $reqPath; result_path = $resPath }

        if ($code -ne 0) {
            $err = if (Test-Path -LiteralPath $errPath) { [IO.File]::ReadAllText($errPath).Trim() } else { '' }
            $tail = ($err -split "`n" | Select-Object -Last 14) -join "`n"
            throw "z2o $Stage ($($entry.suffix)) failed with exit $code`n$tail`nRequest: $reqPath"
        }
        if (-not (Test-Path -LiteralPath $resPath -PathType Leaf)) { throw "No result file from $($entry.suffix): $resPath" }
        $payload = Read-Json $resPath
        $results[$entry.suffix] = if ($payload.Contains('result')) { $payload['result'] } else { $payload }
    }

    $summary = [ordered]@{}
    switch ($Stage) {
        'preflight' {
            $r = $results['preflight']
            $sel = Get-Field $r 'config_selection'
            $summary['work_dir'] = $workRoot
            $summary['configured'] = Get-Field $r 'status'
            $summary['asset_selection'] = Get-Field $r 'asset_selection'
            $summary['note_root_selection'] = Get-Field $r 'note_root_selection'
            $summary['naming_plan'] = Get-Field $r 'naming_plan'
            $summary['item_key'] = Get-Field (Get-Field $r 'item_inspection') 'item_key'
            $summary['search'] = Get-Field $r 'search'
            $summary['item_inspection_error'] = Get-Field $r 'item_inspection_error'
            $summary['zotero_probe'] = Get-Field $r 'zotero_probe'
            $summary['workspace_status'] = if ($workRoot) { 'ready' } else { 'item_selection_required' }
            $summary['supplementary_candidates'] = Get-Field (Get-Field $r 'item_inspection') 'supplementary_candidates'
            $summary['requires_user_confirmation'] = (-not $workRoot) -or (Get-Field $sel 'requires_user_confirmation') -or (Get-Field $summary['asset_selection'] 'requires_user_confirmation') -or (Get-Field $summary['note_root_selection'] 'requires_user_confirmation')
            $summary['selection_status'] = Get-Field $sel 'status'
            $summary['selection_reason'] = Get-Field $sel 'reason'
            $summary['template_root'] = Get-Field $sel 'template_root'
            $summary['template'] = Get-Field (Get-Field $sel 'template') 'file'
            $summary['template_source'] = Get-Field (Get-Field $sel 'template') 'source'
            $mappedTemplates = @((Get-Field $sel 'templates') | Where-Object { $_.exists -eq $true })
            $availableTemplates = @(Get-Field (Get-Field $sel 'template') 'available_templates')
            $summary['usable_templates'] = if ($mappedTemplates.Count -gt 0) { $mappedTemplates.Count } else { $availableTemplates.Count }
            $summary['glossary'] = Get-Field (Get-Field $sel 'glossary') 'path'
            $summary['matched_templates'] = Get-Field $r 'matched_templates'
            $summary['config_selection'] = $sel
        }
        'link-bibliography' { $summary = $results['links'] }
        'verify-pair' { $summary = $results['pair'] }
        'prepare' {
            $r = $results['prepare']
            $summary['tex_status'] = Get-Field $r 'tex_status'
            $summary['tex_reason'] = Get-Field $r 'tex_reason'
            $summary['pdf_markdown'] = Get-Field (Get-Field $r 'pdf_clean_markdown') 'path'
            $summary['tex_markdown'] = Get-Field (Get-Field $r 'tex_clean_markdown') 'path'
            $summary['tex_structure'] = Get-Field (Get-Field $r 'tex_structure') 'path'
            $summary['visual_review_regions'] = Get-Field (Get-Field $r 'visual_review_regions') 'path'
            $summary['engine_comparison'] = Get-Field $r 'engine_comparison'
            $summary['ocr_verify_sheet'] = Get-Field (Get-Field $r 'ocr_verify_sheet') 'path'
            $summary['crop_count'] = Get-Field $r 'crop_count'
            $summary['crop_batches'] = @(@(Get-Field $r 'crop_batches') | ForEach-Object { [string](Get-Field $_ 'path') })
            $summary['crop_contact_sheet_destination'] = Get-Field $r 'crop_contact_sheet_destination'
            if ($r.Contains('crops')) { $summary['crops'] = Get-Field $r 'crops' }
            $summary['matched_glossary'] = Get-Field (Get-Field (Get-Field $r 'matched_glossary') 'file') 'path'
            $summary['supplementary_sources'] = Get-Field $r 'supplementary_sources'
            $summary['metrics'] = Get-Field $r 'metrics'
            $summary['timings_ms'] = Get-Field $r 'timings_ms'
            $summary['receipt'] = Get-Field (Get-Field $r 'receipt') 'path'
        }
        'crop' {
            $assets = [System.Collections.Generic.List[string]]::new()
            $sheets = [System.Collections.Generic.List[string]]::new()
            $count = 0
            foreach ($key in $results.Keys) {
                $r = $results[$key]
                $count += [int](Get-Field $r 'count')
                foreach ($item in @(Get-Field $r 'items')) {
                    if ($null -eq $item) { continue }
                    $asset = Get-Field $item 'asset'
                    if ($null -ne $asset) { $assets.Add([string](Get-Field $asset 'path')) }
                }
                $sheet = Get-Field $r 'contact_sheet'
                if ($null -ne $sheet) { $sheets.Add([string](Get-Field (Get-Field $sheet 'asset') 'path')) }
            }
            $summary['asset_count'] = $count
            $summary['assets'] = @($assets)
            $summary['contact_sheets'] = @($sheets)
        }
        'check' {
            $r = $results['check']
            $s = Get-Field $r 'summary'
            $summary['status'] = Get-Field $r 'status'
            $summary['source_fidelity'] = Get-Field $r 'source_fidelity'
            $summary['mechanical_status'] = Get-Field $s 'mechanical_status'
            $summary['source_coverage'] = Get-Field $s 'source_coverage'
            $failed = @(@(Get-Field $s 'failed_checks') | Where-Object { $null -ne $_ })
            $summary['failed_checks'] = $failed
            $summary['review_prompts_total'] = Get-Field $s 'review_prompts_total'
            $summary['normalization_changes'] = Get-Field $s 'normalization_changes'
            $summary['normalization_unresolved'] = Get-Field $s 'normalization_unresolved'
            $summary['unresolved_items'] = Get-Field $s 'unresolved_items'
            $summary['unresolved_items_basis'] = Get-Field $s 'unresolved_items_basis'
            $summary['issues'] = Get-Field $r 'issues'
            $summary['candidate'] = Get-Field (Get-Field $r 'published_candidate') 'path'
            $summary['candidate_written'] = Get-Field (Get-Field $r 'published_candidate') 'written'
            $summary['receipt'] = Get-Field $r 'receipt'
            $summary['timings_ms'] = Get-Field $r 'timings_ms'
        }
        'publish' {
            $r = $results['publish']
            $commit = Get-Field $r 'commit'
            $summary['status'] = Get-Field $r 'status'
            $summary['note'] = Get-Field (Get-Field $commit 'note') 'path'
            $summary['note_sha256'] = Get-Field $r 'note_sha256'
            $summary['target_path'] = Get-Field $r 'target_path'
            $summary['created_resources'] = @(Get-Field $commit 'created_resources')
            $summary['reused_resources'] = @(Get-Field $commit 'reused_resources')
            $summary['backup_directory'] = Get-Field $commit 'backup_directory'
            $summary['readback'] = Get-Field $commit 'readback'
            $summary['verified_embeds'] = Get-Field $commit 'verified_embeds'
            $summary['obsidian_rendering'] = Get-Field $commit 'obsidian_rendering'
            $summary['scope'] = Get-Field $commit 'scope'
            $summary['publication_state'] = Get-Field $r 'publication_state'
            $summary['source_publication'] = Get-Field $r 'source_publication'
            $summary['publication_receipt'] = Get-Field $commit 'receipt'
            $summary['acceptance'] = Get-Field $r 'acceptance'
        }
        'start-translation' {
            $summary['source'] = $results['start-translation']
        }
    }

    [ordered]@{
        stage = $Stage
        status = 'ok'
        run_id = $runId
        work_dir = $workRoot
        stage_dir = $runRoot
        elapsed_ms = [int]$stageClock.ElapsedMilliseconds
        runtime_elapsed_ms = $totalMs
        runtime = $runtimePath
        runtime_version = $version.version
        requests = @($script:RunMeta.requests | ForEach-Object { $_.request_path })
        results = @($script:RunMeta.requests | ForEach-Object { $_.result_path })
        summary = $summary
    } | ConvertTo-Json -Depth 16
    exit 0
}
catch {
    Stop-Stage $_.Exception.Message
}
