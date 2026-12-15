[CmdletBinding()]
param(
    [string] $BundleReady = '',
    [string] $ExpectedZipSha256 = '',
    [string] $ExpectedManifestSha256 = '',
    [Parameter(Mandatory)][string] $BundleDirectory,
    [Parameter(Mandatory)][string] $UploadDirectory,
    [Parameter(Mandatory)][string] $StepOutput
)

$ErrorActionPreference = 'Stop'

if ($env:RUNNER_OS -cne 'Windows' -or
    $env:GITHUB_REPOSITORY -cne 'AutoDevJapan/civ6-banseiki' -or
    $env:GITHUB_REPOSITORY_ID -cne '1392152644' -or
    $env:CIV6_REPOSITORY_PRIVATE -cne 'false' -or
    $env:GITHUB_REF -cne 'refs/heads/main' -or
    $env:GITHUB_EVENT_NAME -cnotin @('push', 'workflow_dispatch') -or
    $BundleReady -cne 'true') {
    'publish_ready=false' | Out-File -LiteralPath $StepOutput -Encoding utf8 -Append
    exit 0
}
if ($ExpectedZipSha256 -cnotmatch '^[0-9a-f]{64}$' -or
    $ExpectedManifestSha256 -cnotmatch '^[0-9a-f]{64}$' -or
    $env:GITHUB_SHA -cnotmatch '^[0-9a-f]{40}$') {
    throw 'Windows product ZIP is missing its verified source or digest'
}

$head = & git rev-parse --verify HEAD
if ($LASTEXITCODE -ne 0 -or $head -cne $env:GITHUB_SHA) {
    throw 'Windows product ZIP does not belong to the checked-out Actions source'
}
$tree = & git rev-parse --verify 'HEAD^{tree}'
if ($LASTEXITCODE -ne 0 -or $tree -cnotmatch '^[0-9a-f]{40}$') {
    throw 'Windows product ZIP source tree is unavailable'
}

function Get-StreamSha256([IO.Stream] $Stream) {
    (Get-FileHash -InputStream $Stream -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Read-EvidenceEntry([IO.Compression.ZipArchiveEntry] $Entry, [string] $ExpectedSha = '') {
    if ($Entry.Length -lt 1 -or $Entry.Length -gt 16MB) {
        throw "Invalid size for $($Entry.FullName)"
    }
    $entryStream = $Entry.Open()
    try {
        $bytes = [byte[]]::new($Entry.Length)
        $entryStream.ReadExactly($bytes)
        if ($entryStream.ReadByte() -ne -1) {
            throw "Invalid length for $($Entry.FullName)"
        }
        if ($ExpectedSha -and
            [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant() -cne $ExpectedSha) {
            throw "Digest differs for $($Entry.FullName)"
        }
        ConvertFrom-Json -InputObject ([Text.UTF8Encoding]::new($false, $true).GetString($bytes))
    } finally {
        $entryStream.Dispose()
    }
}

$name = 'civ6-windows-product.zip'
$images = @(
    'civ6-autotest.exe',
    'civ6-startup-diagnostics.exe',
    'civ6-bootstrap-scene.exe',
    'civ6_native_bridge_rs.dll',
    'civ6_bootstrap_rs.dll'
)
$allowed = $images + @('manifest.json', 'cargo-artifacts.json')
$zip = Join-Path $BundleDirectory $name
$held = [IO.File]::Open($zip, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    if ((Get-StreamSha256 $held) -cne $ExpectedZipSha256) {
        throw 'Windows product ZIP digest differs from the prepared digest'
    }
    $bytes = $held.Length
    $held.Position = 0
    $archive = [IO.Compression.ZipArchive]::new($held, [IO.Compression.ZipArchiveMode]::Read, $true)
    try {
        $entries = [Collections.Generic.Dictionary[string,IO.Compression.ZipArchiveEntry]]::new([StringComparer]::Ordinal)
        foreach ($entry in $archive.Entries) {
            if ($entry.FullName -cnotin $allowed -or !$entries.TryAdd($entry.FullName, $entry)) {
                throw 'Windows product ZIP contains an unexpected or duplicate entry'
            }
        }
        if ($entries.Count -ne $allowed.Count) {
            throw 'Windows product ZIP must contain exactly seven verified entries'
        }

        $manifest = Read-EvidenceEntry $entries['manifest.json'] $ExpectedManifestSha256
        if ($manifest.schema -cne 'civ6-windows-release-manifest/v1' -or
            $manifest.artifact_coverage -cne 'all_roles_verified' -or
            $manifest.build.source_sha -cne $head -or $manifest.build.source_tree -cne $tree -or
            $manifest.bundle.expected_entries -ne 7 -or @($manifest.artifacts).Count -ne 5) {
            throw 'Windows product manifest does not describe the verified Actions source and five images'
        }
        $cargo = Read-EvidenceEntry $entries['cargo-artifacts.json']
        if ($cargo.schema -cne 'civ6-windows-selected-cargo/v1' -or
            $cargo.source_sha -cne $head -or $cargo.source_tree -cne $tree -or
            $cargo.manifest_sha256 -cne $ExpectedManifestSha256 -or
            $cargo.cargo_metadata_sha256 -cne $manifest.build.cargo_metadata_sha256 -or
            @($cargo.records).Count -ne 5) {
            throw 'Selected Cargo metadata does not match the verified Actions source and manifest'
        }
        foreach ($file in $images) {
            $item = @($manifest.artifacts | Where-Object file -CEQ $file)
            $record = @($cargo.records | Where-Object file -CEQ $file)
            if ($item.Count -ne 1 -or $record.Count -ne 1 -or
                $item[0].verification.status -cne 'verified' -or
                $item[0].verification.release.file -cne $file -or
                $record[0].target -cne $item[0].target -or
                $entries[$file].Length -lt 1 -or $entries[$file].Length -gt 128MB -or
                $entries[$file].Length -ne $item[0].verification.release.bytes) {
                throw "Windows product ZIP does not contain verified evidence for $file"
            }
            $imgStream = $entries[$file].Open()
            try {
                if ((Get-StreamSha256 $imgStream) -cne $item[0].verification.release.sha256) {
                    throw "Windows product ZIP image digest differs for $file"
                }
            } finally {
                $imgStream.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }

    New-Item -ItemType Directory -Path $UploadDirectory | Out-Null
    $upload = Join-Path (Resolve-Path -LiteralPath $UploadDirectory).ProviderPath $name
    $staged = [IO.File]::Open($upload, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try {
        $held.Position = 0
        $held.CopyTo($staged)
        $staged.Position = 0
        if ($staged.Length -ne $bytes -or (Get-StreamSha256 $staged) -cne $ExpectedZipSha256) {
            throw 'Staged Windows product ZIP differs from the verified bytes'
        }
    } finally {
        $staged.Dispose()
    }
} finally {
    $held.Dispose()
}

@('publish_ready=true', "artifact_path=$upload", "artifact_sha256=$ExpectedZipSha256", "artifact_bytes=$bytes") |
    Out-File -LiteralPath $StepOutput -Encoding utf8 -Append
