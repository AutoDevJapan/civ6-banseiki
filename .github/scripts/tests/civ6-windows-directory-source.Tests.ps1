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

function Read-CargoArtifacts([string] $CargoOutput, [bool] $ExpectOverride) {
    $artifacts = @(Get-Content -LiteralPath $CargoOutput -Encoding utf8 | ConvertFrom-Json |
        Where-Object reason -CEQ 'compiler-artifact')
    # The same package name can resolve to a different directory source.
    $records = @($artifacts | Where-Object { $_.target.name -ceq 'fixture_only' })
    if ($records.Count -ne 1 -or $records[0].target.kind.Count -ne 1 -or $records[0].target.kind[0] -cne 'lib') {
        throw 'Expected exactly one fixture_only library in the Cargo build'
    }
    $package = Join-Path $source $dependency
    $record = $records[0]
    if (![string]::Equals($record.manifest_path, (Join-Path $package 'Cargo.toml'), [StringComparison]::OrdinalIgnoreCase) -or
        ![string]::Equals($record.target.src_path, (Join-Path $package 'src/lib.rs'), [StringComparison]::OrdinalIgnoreCase)) {
        throw "Cargo did not build fixture_only from $dependency"
    }

    $executables = @{}
    foreach ($target in $targets) {
        $matchesForTarget = @($artifacts | Where-Object { $_.target.name -ceq $target })
        if ($matchesForTarget.Count -ne 1) { throw "Expected one Cargo artifact for $target" }
        $artifact = $matchesForTarget[0]
        $profile = $artifact.profile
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

function Test-PackageResult($Bundle, $Summary, $Receipt, $Readback, $Compiled) {
    $missing = @('civ6_native_bridge_rs.dll', 'civ6_bootstrap_rs.dll')
    if ($Summary.bundle_ready -isnot [bool] -or $Summary.bundle_ready -or @($Summary.blockers).Count -ne 2 -or
        (Compare-Object $missing $Summary.blockers.file -CaseSensitive) -or
        @($Summary.blockers | Where-Object reason -CNE 'cargo_target_missing').Count -or
        (Get-Content -LiteralPath $Bundle.StepOutput -Raw).Trim() -cne 'bundle_ready=false' -or
        (Test-Path -LiteralPath "$($Bundle.OutputDirectory)/civ6-windows-product.zip")) {
        throw 'Expected exactly two missing targets and no Windows ZIP'
    }

    $manifest = Get-Content -LiteralPath "$($Bundle.OutputDirectory)/manifest.json" -Raw | ConvertFrom-Json
    if ($manifest.artifact_coverage -cne 'incomplete' -or $manifest.artifacts.Count -ne 5 -or
        $manifest.build.source_sha -cne $Bundle.SourceSha -or
        $manifest.build.source_tree -cne (git rev-parse 'HEAD^{tree}') -or
        $manifest.build.source_file_count -ne $Bundle.SourceFileCount -or
        $manifest.build.source_inventory_sha256 -cne $Bundle.SourceInventorySha256 -or
        $manifest.build.cargo_metadata_sha256 -cne $Bundle.CargoMetadataSha256) {
        throw 'Manifest differs from the fixture build'
    }
    $verified = @($manifest.artifacts | Where-Object { $_.verification.status -ceq 'verified' })
    if ($verified.Count -ne 3 -or (Compare-Object $targets $verified.target -CaseSensitive)) {
        throw 'Expected exactly three verified executables'
    }
    $pe = Get-Content -LiteralPath $Bundle.PeVerification -Raw | ConvertFrom-Json
    if ($Readback.cargo_stdout_sha256 -cne $Receipt.cargo_stdout_sha256 -or
        $pe.cargo_stdout_sha256 -cne $Receipt.cargo_stdout_sha256) {
        throw 'Windows image reports refer to different Cargo output'
    }
    foreach ($entry in $verified) {
        $name = "$($entry.target).exe"
        $built = Get-Item -LiteralPath (Join-Path $release $name)
        $staged = Get-Item -LiteralPath (Join-Path $Bundle.PackageInputs $name)
        $hash = Get-Digest $built.FullName
        $artifact = $Compiled[$entry.target]
        $records = foreach ($report in $Receipt, $pe, $Readback) {
            $items = @($report.artifacts | Where-Object file -CEQ $name)
            if ($items.Count -ne 1) { throw "Expected one record per stage for $name" }
            $items[0]
        }
        foreach ($record in ($records + $entry.verification.release)) {
            if (![object]::Equals($record.opt_level, $artifact.profile.opt_level) -or
                ![object]::Equals($record.fresh, $artifact.fresh)) {
                throw "Release record differs from the Cargo build for $name"
            }
            if ($record.bytes -isnot [long] -or $record.bytes -ne $built.Length -or $record.bytes -ne $staged.Length) {
                throw "Incorrect byte count for $name"
            }
            if ($record.file -cne $name -or $record.target -cne $entry.target -or $record.sha256 -cne $hash) {
                throw "Inconsistent release record for $name"
            }
        }
        $cargo = $entry.verification.cargo
        foreach ($field in 'opt_level', 'debuginfo', 'debug_assertions', 'overflow_checks', 'test') {
            if (!$cargo.profile.PSObject.Properties[$field] -or
                ![object]::Equals($cargo.profile.$field, $artifact.profile.$field)) {
                throw "Manifest profile field $field differs from Cargo for $name"
            }
        }
        if ($entry.kind -cne 'exe' -or $entry.file -cne $name -or (Get-Digest $staged.FullName) -cne $hash -or
            $cargo.cargo_stdout_sha256 -cne $Receipt.cargo_stdout_sha256) {
            throw "Unexpected release evidence for $name"
        }
    }
    $verified.Count
}

function Test-DirectorySource([string] $Mode, [switch] $OverrideProfile) {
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
        $recorded = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
        if ($recorded.cargo_stdout_sha256 -cne $digest) {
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
        $readback = & $Verifier verified-package-inputs $inputs --receipt $receipt --receipt-sha256 $sha | ConvertFrom-Json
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
        $result = & "$scripts/civ6-prepare-windows-bundle.ps1" @bundle | ConvertFrom-Json
        $verifiedCount = Test-PackageResult $bundle $result $recorded $readback $compiled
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
$root = [IO.Directory]::CreateTempSubdirectory('cargo directory source ').FullName
try {
    $cases = @((Test-DirectorySource 'empty'), (Test-DirectorySource 'populated' -OverrideProfile))
} finally {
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
