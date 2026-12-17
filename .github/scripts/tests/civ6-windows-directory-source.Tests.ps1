[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $InventoryTool,
    [Parameter(Mandatory)][string] $Verifier,
    [Parameter(Mandatory)][string] $ManifestTool,
    [string] $CargoCommand = 'cargo'
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows) { throw 'The directory source packaging tests require Windows' }
# Reject redirected repository state before creating any fixture files.
foreach ($key in 'GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR',
                 'GIT_OBJECT_DIRECTORY', 'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'GIT_CONFIG') {
    if ($null -ne [Environment]::GetEnvironmentVariable($key)) {
        throw "Unexpected $key in the directory source test environment"
    }
}

$InventoryTool = (Resolve-Path -LiteralPath $InventoryTool).ProviderPath
$Verifier = (Resolve-Path -LiteralPath $Verifier).ProviderPath
$ManifestTool = (Resolve-Path -LiteralPath $ManifestTool).ProviderPath
$scripts = Split-Path -Parent $PSScriptRoot
$targets = @('civ6-autotest', 'civ6-startup-diagnostics', 'civ6-bootstrap-scene')
$dependency = 'vendor/fixture-only'

function Get-Digest([string] $Path) {
    (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant()
}

function Write-InputFile([string] $Path, [string[]] $Lines) {
    $file = Join-Path $source $Path
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file))
    [IO.File]::WriteAllText($file, ($Lines -join [char]10) + [char]10)
}

function New-DirectorySource([bool] $Populated) {
    # The only dependency is local test data, including its checksum manifest.
    Write-InputFile '.cargo/config.toml' @(
        '[source.crates-io]', 'replace-with = "test-only"', '[source.test-only]', 'directory = "vendor"'
    )
    Write-InputFile 'vendor/fixture-only/Cargo.toml' @(
        '[package]', 'name = "fixture-only"', 'version = "0.0.1"', 'edition = "2021"', 'publish = false'
    )
    Write-InputFile 'vendor/fixture-only/src/lib.rs' 'pub const LABEL: &str = "test data";'
    $files = [ordered]@{}
    if ($Populated) {
        foreach ($path in 'Cargo.toml', 'src/lib.rs') { $files[$path] = Get-Digest "vendor/fixture-only/$path" }
    }
    Write-InputFile 'vendor/fixture-only/.cargo-checksum.json' (@{ package = $null; files = $files } | ConvertTo-Json -Compress)
    Write-InputFile 'tools/Cargo.toml' @(
        '[workspace]', 'members = ["civ6-autotest-rs"]', 'resolver = "2"',
        '[profile.release]', 'opt-level = "s"', 'overflow-checks = true'
    )
    Write-InputFile 'tools/civ6-autotest-rs/Cargo.toml' @(
        '[package]', 'name = "civ6-autotest-rs"', 'version = "0.0.0"', 'edition = "2021"',
        'publish = false', '[dependencies]', 'fixture-only = "=0.0.1"'
    )
    foreach ($exe in $targets) {
        Write-InputFile "tools/civ6-autotest-rs/src/bin/$exe.rs" ('fn main() { println!("' + $exe + ' {}", fixture_only::LABEL); }')
    }
}

function Get-ChecksumCount([string] $Inventory, [string] $Mode) {
    # Make sure the two cases actually exercise different checksum maps.
    $paths = [IO.File]::ReadAllText($Inventory)
    foreach ($name in 'Cargo.toml', 'src/lib.rs', '.cargo-checksum.json') {
        if (!$paths.Contains("`t$dependency/$name`0")) {
            throw "Missing directory source file $name in the input inventory"
        }
    }
    $map = (Get-Content -Raw -LiteralPath "$dependency/.cargo-checksum.json" | ConvertFrom-Json -AsHashtable).files
    $expected = if ($Mode -ceq 'empty') { 0 } else { 2 }
    if ($map -isnot [Collections.IDictionary] -or $map.Count -ne $expected) {
        throw "Unexpected checksum count for $Mode"
    }
    if ($expected) {
        foreach ($name in 'Cargo.toml', 'src/lib.rs') {
            if ($map[$name] -cne (Get-Digest "$dependency/$name")) { throw "Wrong checksum for $name" }
        }
    }
    $map.Count
}

function Assert-JsonFields($Record, [string[]] $Fields) {
    if ($Record -isnot [System.Management.Automation.PSCustomObject]) { throw 'Expected a JSON object' }
    # PowerShell's property lookup ignores case and returns null for absent keys.
    $names = @($Record.PSObject.Properties.Name)
    foreach ($field in $Fields) {
        if ([array]::IndexOf($names, $field) -lt 0) { throw "Missing JSON field $field" }
    }
}

function Read-CargoArtifacts([string] $CargoOutput, [bool] $ExpectOverride) {
    # Parse only object lines, keeping the original transcript for all digests.
    $finished = $false
    $utf8 = [Text.UTF8Encoding]::new($false, $true)
    $text = $utf8.GetString([IO.File]::ReadAllBytes($CargoOutput))
    $artifacts = foreach ($line in $text.Split([char]10)) {
        $message = $line.Trim()
        if (!$message) { continue }
        if ($finished) { throw 'Unexpected data after Cargo build completion' }
        if (!$message.StartsWith('{', [StringComparison]::Ordinal)) { continue }
        $doc = $null
        try {
            $doc = [Text.Json.JsonDocument]::Parse($message, [Text.Json.JsonDocumentOptions]::new())
            $reason = $doc.RootElement.GetProperty('reason').GetString()
            $finished = [object]::Equals($reason, 'build-finished')
            if ($finished) { $success = $doc.RootElement.GetProperty('success').ValueKind }
        } catch {
            throw 'Invalid Cargo JSON message'
        } finally {
            if ($doc) { $doc.Dispose() }
        }
        if ($finished -and $success -ne [Text.Json.JsonValueKind]::True) { throw 'Unsuccessful Cargo build' }
        if ([object]::Equals($reason, 'compiler-artifact')) { ConvertFrom-Json -InputObject $message }
    }
    if (!$finished) { throw 'Cargo build completion is missing' }
    # The same package name can resolve to a different directory source.
    $records = @($artifacts | Where-Object { [object]::Equals($_.target.name, 'fixture_only') })
    if ($records.Count -ne 1 -or $records[0].target.kind.Count -ne 1 -or ![object]::Equals($records[0].target.kind[0], 'lib')) {
        throw 'Expected exactly one fixture_only library in the Cargo build'
    }
    $package = Join-Path $source $dependency
    $record = $records[0]
    Assert-JsonFields $record @('target', 'manifest_path')
    Assert-JsonFields $record.target @('name', 'kind', 'src_path')
    if ($record.manifest_path -isnot [string] -or $record.target.src_path -isnot [string] -or
        ![string]::Equals($record.manifest_path, (Join-Path $package 'Cargo.toml'), [StringComparison]::OrdinalIgnoreCase) -or
        ![string]::Equals($record.target.src_path, (Join-Path $package 'src/lib.rs'), [StringComparison]::OrdinalIgnoreCase)) {
        throw "Cargo did not build fixture_only from $dependency"
    }

    $executables = @{}
    foreach ($target in $targets) {
        $matchesForTarget = @($artifacts | Where-Object { [object]::Equals($_.target.name, $target) })
        if ($matchesForTarget.Count -ne 1) { throw "Expected one Cargo artifact for $target" }
        $artifact = $matchesForTarget[0]
        $profile = $artifact.profile
        Assert-JsonFields $artifact @('target', 'fresh', 'profile')
        Assert-JsonFields $artifact.target @('name')
        Assert-JsonFields $profile @('opt_level', 'debuginfo', 'debug_assertions', 'overflow_checks', 'test')
        if ($ExpectOverride -and (
            ![object]::Equals($profile.opt_level, '0') -or
            ![object]::Equals($profile.debuginfo, 'line-tables-only') -or
            ![object]::Equals($profile.debug_assertions, $true) -or
            ![object]::Equals($profile.overflow_checks, $false))) {
            throw "Cargo did not apply the fixture package override to $target"
        }
        $executables[$target] = $artifact
    }
    $executables
}

function Test-ChangedDependency([bool] $Populated) {
    $PSNativeCommandUseErrorActionPreference = $false
    $relative = "$dependency/src/lib.rs"
    $file = Join-Path $source $relative
    $original = [IO.File]::ReadAllBytes($file)
    $before = Get-Digest $file
    try {
        Write-InputFile $relative 'pub const LABEL: &str = "test edit";'
        $after = Get-Digest $file
        if ((Get-Item -LiteralPath $file).Length -ne $original.Length -or $before -ceq $after) {
            throw 'Expected a same-size change to the dependency'
        }

        # Git must notice this edit even when Cargo has no per-file checksums.
        $output = & $InventoryTool verify $head $inventory 2> "$dir/drift.stderr"
        if ($LASTEXITCODE -ne 1 -or $output -or
            (Get-Content -Raw -LiteralPath "$dir/drift.stderr").Trim() -cne "Tracked input $relative differs from its committed Git blob") {
            throw "The $mode checksum case did not reject the changed source"
        }
        if ($Populated) {
            # A fresh target forces Cargo to check the directory source again.
            & $CargoCommand check --offline --locked --manifest-path tools/Cargo.toml --workspace --bins `
                --target-dir "$dir/recheck" > "$dir/recheck.stdout" 2> "$dir/recheck.stderr"
            $status = $LASTEXITCODE
            $errorText = Get-Content -Raw -LiteralPath "$dir/recheck.stderr"
            if ($status -ne 101 -or !$errorText.Contains($before) -or !$errorText.Contains($after)) {
                throw 'Expected Cargo to report the recorded and changed dependency checksums'
            }
        }
    } finally {
        [IO.File]::WriteAllBytes($file, $original)
    }
}

function Get-ImageIndex($Rows, [string[]] $Files, [string] $Stage) {
    if ($Rows -isnot [array] -or $Rows.Count -ne $Files.Count) {
        throw "Unexpected image count in $Stage"
    }
    $index = [Collections.Generic.Dictionary[string,object]]::new([StringComparer]::Ordinal)
    foreach ($row in $Rows) {
        Assert-JsonFields $row @('target', 'file')
        if ($row.file -isnot [string] -or [array]::IndexOf($Files, $row.file) -lt 0 -or
            ![object]::Equals($row.target, [IO.Path]::GetFileNameWithoutExtension($row.file)) -or
            !$index.TryAdd($row.file, $row)) {
            throw "Unexpected or duplicate image in $Stage"
        }
    }
    $index
}

function Test-PackageResult($Bundle, $Summary, $Receipt, $Readback, $Compiled) {
    $files = @($targets | ForEach-Object { "$_.exe" })
    $missing = @('civ6_native_bridge_rs.dll', 'civ6_bootstrap_rs.dll')
    Assert-JsonFields $Summary @('bundle_ready', 'blockers')
    if (![object]::Equals($Summary.bundle_ready, $false) -or $Summary.blockers -isnot [array] -or
        $Summary.blockers.Count -ne $missing.Count -or
        (Get-Content -LiteralPath $Bundle.StepOutput -Raw).Trim() -cne 'bundle_ready=false' -or
        (Test-Path -LiteralPath "$($Bundle.OutputDirectory)/civ6-windows-product.zip")) {
        throw 'Expected exactly two missing targets and no Windows ZIP'
    }

    $manifest = Get-Content -LiteralPath "$($Bundle.OutputDirectory)/manifest.json" -Raw | ConvertFrom-Json -NoEnumerate
    Assert-JsonFields $manifest @('artifact_coverage', 'artifacts', 'build')
    $proof = $manifest.build
    Assert-JsonFields $proof @('source_sha', 'source_tree', 'source_file_count', 'source_inventory_sha256',
        'cargo_metadata_sha256', 'cargo_stdout_sha256')
    $digest = $Receipt.cargo_stdout_sha256
    if (![object]::Equals($manifest.artifact_coverage, 'incomplete') -or
        ![object]::Equals($proof.source_sha, $Bundle.SourceSha) -or
        ![object]::Equals($proof.source_tree, (git rev-parse 'HEAD^{tree}')) -or
        $proof.source_file_count -isnot [long] -or $proof.source_file_count -ne $Bundle.SourceFileCount -or
        ![object]::Equals($proof.source_inventory_sha256, $Bundle.SourceInventorySha256) -or
        ![object]::Equals($proof.cargo_metadata_sha256, $Bundle.CargoMetadataSha256) -or
        $digest -isnot [string] -or $digest -cnotmatch '\A[0-9a-f]{64}\z' -or
        $proof.cargo_stdout_sha256 -isnot [array] -or $proof.cargo_stdout_sha256.Count -ne 1 -or
        ![object]::Equals($proof.cargo_stdout_sha256[0], $digest)) {
        throw 'Manifest differs from the fixture build'
    }

    $entries = Get-ImageIndex $manifest.artifacts ($files + $missing) 'manifest'
    foreach ($name in $missing) {
        $blocker = @($Summary.blockers | Where-Object { [object]::Equals($_.file, $name) })
        if ($blocker.Count -ne 1) { throw "Expected one blocker for $name" }
        Assert-JsonFields $blocker[0] @('file', 'reason')
        $entry = $entries[$name]
        Assert-JsonFields $entry @('kind', 'verification')
        Assert-JsonFields $entry.verification @('status', 'reason')
        if (![object]::Equals($blocker[0].reason, 'cargo_target_missing') -or
            ![object]::Equals($entry.kind, 'dll') -or ![object]::Equals($entry.verification.status, 'missing') -or
            ![object]::Equals($entry.verification.reason, $blocker[0].reason)) {
            throw "Incorrect blocker for $name"
        }
    }

    $reports = [ordered]@{
        receipt = $Receipt
        verified = Get-Content -LiteralPath $Bundle.PeVerification -Raw | ConvertFrom-Json -NoEnumerate
        readback = $Readback
    }
    foreach ($stage in @($reports.Keys)) {
        $report = $reports[$stage]
        Assert-JsonFields $report @('cargo_stdout_sha256', 'artifacts')
        if (![object]::Equals($report.cargo_stdout_sha256, $digest)) {
            throw "Cargo output digest differs in $stage"
        }
        $reports[$stage] = Get-ImageIndex $report.artifacts $files $stage
    }
    foreach ($name in $files) {
        $entry = $entries[$name]
        Assert-JsonFields $entry @('kind', 'verification')
        Assert-JsonFields $entry.verification @('status', 'release', 'cargo')
        if (![object]::Equals($entry.kind, 'exe') -or ![object]::Equals($entry.verification.status, 'verified')) {
            throw "Expected a verified executable for $name"
        }
        $built = Get-Item -LiteralPath (Join-Path $release $name)
        $staged = Get-Item -LiteralPath (Join-Path $Bundle.PackageInputs $name)
        $hash = Get-Digest $built.FullName
        $artifact = $Compiled[$entry.target]
        foreach ($stage in 'receipt', 'verified', 'readback', 'manifest') {
            if ($stage -eq 'manifest') { $record = $entry.verification.release }
            else { $record = $reports[$stage][$name] }
            Assert-JsonFields $record @('file', 'target', 'sha256', 'bytes', 'opt_level', 'fresh')
            foreach ($field in 'opt_level', 'fresh') {
                $expected = if ($field -eq 'opt_level') { $artifact.profile.opt_level } else { $artifact.fresh }
                if (![object]::Equals($record.$field, $expected)) {
                    throw "Release field $field differs from Cargo for $name in $stage"
                }
            }
            if ($record.bytes -isnot [long] -or $record.bytes -ne $built.Length -or $record.bytes -ne $staged.Length) {
                throw "Incorrect byte count for $name"
            }
            if (![object]::Equals($record.file, $name) -or ![object]::Equals($record.target, $entry.target) -or
                ![object]::Equals($record.sha256, $hash)) {
                throw "Inconsistent release record for $name in $stage"
            }
        }
        $cargo = $entry.verification.cargo
        Assert-JsonFields $cargo @('cargo_stdout_sha256', 'profile')
        $fields = @('opt_level', 'debuginfo', 'debug_assertions', 'overflow_checks', 'test')
        Assert-JsonFields $cargo.profile $fields
        foreach ($field in $fields) {
            if (![object]::Equals($cargo.profile.$field, $artifact.profile.$field)) {
                throw "Manifest profile field $field differs from Cargo for $name"
            }
        }
        if ((Get-Digest $staged.FullName) -cne $hash -or ![object]::Equals($cargo.cargo_stdout_sha256, $digest)) {
            throw "Unexpected release evidence for $name"
        }
    }
    $files.Count
}

function Test-SummaryAliases($Bundle) {
    # Reuse the same verified inputs. Only the output paths change.
    foreach ($kind in 'separators', 'hardlink') {
        $probe = $Bundle.Clone()
        $probe.OutputDirectory = "$($Bundle.OutputDirectory)-$kind"
        $probe.StepOutput = "$($Bundle.StepOutput)-$kind"
        $probe.JobSummary = $probe.StepOutput.Replace('\', '/')
        if ($kind -ceq 'hardlink') {
            [IO.File]::WriteAllText($probe.StepOutput, '')
            $probe.JobSummary = "$($probe.StepOutput)-link"
            $null = New-Item -ItemType HardLink -Path $probe.JobSummary -Target $probe.StepOutput
        }
        $result = & "$scripts/civ6-prepare-windows-bundle.ps1" @probe 3> $null | ConvertFrom-Json -NoEnumerate
        if ($LASTEXITCODE -ne 0 -or ![object]::Equals($result.bundle_ready, $false) -or
            ![object]::Equals([IO.File]::ReadAllText($probe.StepOutput), 'bundle_ready=false' + [Environment]::NewLine)) {
            throw "Expected only the machine result for a summary alias ($kind)"
        }
    }
}

function Test-DirectorySource([string] $Mode, [switch] $OverrideProfile, [string] $JobSummary) {
    $populated = $Mode -ceq 'populated'
    $dir = Join-Path $root $Mode
    $source = [IO.Directory]::CreateDirectory((Join-Path $dir 'source')).FullName
    $env:CARGO_TARGET_DIR = Join-Path $dir 'target'
    $release = Join-Path $env:CARGO_TARGET_DIR 'release'
    Push-Location -LiteralPath $source
    try {
        Copy-Item -LiteralPath "$scripts/../../rust-toolchain.toml" -Destination $source
        New-DirectorySource $populated
        & $CargoCommand generate-lockfile --offline --manifest-path tools/Cargo.toml 2> "$dir/lock.stderr"
        git init -q --object-format=sha1 --template=
        git -c core.autocrlf=false add --force -- .cargo vendor tools rust-toolchain.toml
        git -c user.name=Fixture -c user.email=fixture@example.invalid -c "core.hooksPath=$dir/hooks" commit -qm fixture --no-gpg-sign
        $head = git rev-parse HEAD
        $inventory = Join-Path $dir 'inventory'
        $count = & $InventoryTool capture $head $inventory
        $inventorySha = Get-Digest $inventory
        $checksumCount = Get-ChecksumCount $inventory $Mode

        $build = @{
            CargoCommand = $CargoCommand
            CargoArguments = @('build', '--release', '--locked', '--offline', '--manifest-path', 'tools/Cargo.toml',
                '--workspace', '--bins')
            CargoOutput = Join-Path $dir 'cargo.jsonl'
            CargoErrors = Join-Path $dir 'cargo.stderr'
        }
        # Reuse the second build to exercise a package override. The dependency
        # keeps the workspace profile and must not supply the EXE settings.
        if ($OverrideProfile) {
            $build.CargoArguments += @(
                '--config', 'profile.release.package.civ6-autotest-rs.opt-level=0',
                '--config', 'profile.release.package.civ6-autotest-rs.debug="line-tables-only"',
                '--config', 'profile.release.package.civ6-autotest-rs.debug-assertions=true',
                '--config', 'profile.release.package.civ6-autotest-rs.overflow-checks=false'
            )
        }
        $digest = & "$scripts/civ6-capture-windows-cargo.ps1" @build
        $receipt = Join-Path $dir 'receipt.json'
        $sha = & $Verifier capture-cargo-exes $build.CargoOutput $release $receipt
        $recorded = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json -NoEnumerate
        if (![object]::Equals($recorded.cargo_stdout_sha256, $digest)) {
            throw 'Cargo output differs from the captured bytes'
        }
        $compiled = Read-CargoArtifacts $build.CargoOutput $OverrideProfile.IsPresent

        $metadata = Join-Path $dir 'metadata.json'
        & $CargoCommand metadata --offline --locked --manifest-path tools/Cargo.toml --no-deps --format-version 1 > $metadata 2> "$dir/metadata.stderr"
        Test-ChangedDependency $populated
        if ((& $InventoryTool verify $head $inventory) -ne $count -or (Get-Digest $inventory) -cne $inventorySha) {
            throw 'Build inputs changed after restoring the dependency'
        }

        $pe = Join-Path $dir 'verified.json'
        $inputs = Join-Path $dir 'inputs'
        & $Verifier cargo-exes $build.CargoOutput $release --receipt $receipt --receipt-sha256 $sha --package-input-dir $inputs > $pe
        $readback = & $Verifier verified-package-inputs $inputs --receipt $receipt --receipt-sha256 $sha | ConvertFrom-Json -NoEnumerate
        $bundle = @{
            ManifestTool = $ManifestTool
            SourceSha = $head
            SourceInventory = $inventory
            SourceFileCount = $count
            SourceInventorySha256 = $inventorySha
            CargoMetadata = $metadata
            CargoMetadataSha256 = Get-Digest $metadata
            CargoOutput = $build.CargoOutput
            PeVerification = $pe
            PeVerificationSha256 = Get-Digest $pe
            PackageInputs = $inputs
            OutputDirectory = Join-Path $dir 'bundle'
            StepOutput = Join-Path $dir 'test-outputs'
        }
        if ($JobSummary) { $bundle.JobSummary = $JobSummary }
        $result = & "$scripts/civ6-prepare-windows-bundle.ps1" @bundle | ConvertFrom-Json -NoEnumerate
        $verifiedCount = Test-PackageResult $bundle $result $recorded $readback $compiled
        if ($JobSummary) { Test-SummaryAliases $bundle }
        [ordered]@{
            checksums = $checksumCount
            source_change_rejected = $true
            verified_exes = $verifiedCount
            bundle_ready = $result.bundle_ready
        }
    } finally {
        Pop-Location
    }
}

$originalTarget = $env:CARGO_TARGET_DIR
$originalSummary = $env:GITHUB_STEP_SUMMARY
$root = [IO.Directory]::CreateTempSubdirectory('cargo directory source ').FullName
try {
    # Keep both fixtures away from the real job summary, even if the script starts using the environment.
    $jobFile = Join-Path $root 'job.md'
    $env:GITHUB_STEP_SUMMARY = $jobFile
    [IO.File]::WriteAllText($jobFile, 'Existing job summary')
    $summaryFile = Join-Path $root 'fixture.md'
    Set-Content -LiteralPath $summaryFile -Encoding utf8 -Value 'Earlier step'
    $cases = @(
        Test-DirectorySource 'empty' -JobSummary $summaryFile
        Test-DirectorySource 'populated' -OverrideProfile
    )
    $expected = @(
        'Earlier step'
        '**Windows product ZIP was not created.**'
        ''
        '- `civ6_native_bridge_rs.dll` — Cargo target missing'
        '- `civ6_bootstrap_rs.dll` — Cargo target missing'
        ''
    ) -join [Environment]::NewLine
    if (![object]::Equals([IO.File]::ReadAllText($summaryFile), $expected)) {
        throw 'Expected the missing Windows ZIP and both DLL targets after the earlier summary line'
    }
    if (![object]::Equals([IO.File]::ReadAllText($jobFile), 'Existing job summary')) {
        throw 'Directory source tests must not write to the job summary'
    }
} finally {
    $env:GITHUB_STEP_SUMMARY = $originalSummary
    $env:CARGO_TARGET_DIR = $originalTarget
    $scratch = Get-Item -LiteralPath $root
    if ($scratch.Parent.FullName -ne [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetTempPath()) -or
        !$scratch.Name.StartsWith('cargo directory source ') -or $scratch.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected test directory'
    }
    # Git marks its own loose objects read-only on Windows.
    foreach ($mode in 'empty', 'populated') {
        $objects = Join-Path $scratch.FullName "$mode/source/.git/objects"
        if (Test-Path -LiteralPath $objects) {
            Get-ChildItem -LiteralPath $objects -Recurse -File -ReadOnly | ForEach-Object { $_.IsReadOnly = $false }
        }
    }
    [IO.Directory]::Delete($scratch.FullName, $true)
}
@{ passed = $cases.Count; cases = $cases } | ConvertTo-Json -Depth 4 -Compress
