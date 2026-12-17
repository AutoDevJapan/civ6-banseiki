[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ManifestTool,
    [Parameter(Mandatory)][string]$SourceSha,
    [Parameter(Mandatory)][string]$SourceInventory,
    [Parameter(Mandatory)][int]$SourceFileCount,
    [Parameter(Mandatory)][string]$SourceInventorySha256,
    [Parameter(Mandatory)][string]$CargoMetadata,
    [Parameter(Mandatory)][string]$CargoMetadataSha256,
    [Parameter(Mandatory)][string]$CargoOutput,
    [Parameter(Mandatory)][string]$PeVerification,
    [Parameter(Mandatory)][string]$PeVerificationSha256,
    [Parameter(Mandatory)][string]$PackageInputs,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [Parameter(Mandatory)][string]$StepOutput,
    [string]$JobSummary
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$header = @(Get-Content -LiteralPath $SourceInventory -Encoding utf8 -TotalCount 3)
if ($header.Count -ne 3 -or $header[0] -cne 'civ6-git-build-inputs/v1' -or $header[1] -cne $SourceSha) {
    throw 'Source inventory header does not match the Windows checkout'
}

New-Item -ItemType Directory -Path $OutputDirectory | Out-Null
$proof = Join-Path $OutputDirectory 'build-proof.json'
$manifest = Join-Path $OutputDirectory 'manifest.json'
$zip = Join-Path $OutputDirectory 'civ6-windows-product.zip'

# Keep the build-time PE receipt read-locked until compose has consumed it.
$receipt = [IO.File]::Open($PeVerification, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    if ($receipt.Length -lt 1 -or $receipt.Length -gt 16KB) {
        throw 'Windows release PE receipt size is invalid'
    }
    if ((Get-FileHash -InputStream $receipt -Algorithm SHA256).Hash.ToLowerInvariant() -cne $PeVerificationSha256) {
        throw 'Windows release PE receipt digest differs'
    }
    $receipt.Position = 0
    $reader = [IO.StreamReader]::new($receipt, [Text.UTF8Encoding]::new($false), $false, 1024, $true)
    try {
        $cargoSha = (ConvertFrom-Json -InputObject $reader.ReadToEnd()).cargo_stdout_sha256
    } finally {
        $reader.Dispose()
    }
    if ($cargoSha -cnotmatch '^[0-9a-f]{64}$') {
        throw 'Windows release PE receipt has no Cargo transcript digest'
    }

    @{
        source_sha = $SourceSha
        source_tree = $header[2]
        source_file_count = $SourceFileCount
        source_inventory_sha256 = $SourceInventorySha256
        cargo_metadata_sha256 = $CargoMetadataSha256
        cargo_stdout_sha256 = @($cargoSha)
        pe_verification_sha256 = @($PeVerificationSha256)
    } | ConvertTo-Json -Compress | Set-Content -LiteralPath $proof -Encoding utf8

    & $ManifestTool compose $proof $SourceInventory $CargoMetadata --cargo-output $CargoOutput --pe-verification $PeVerification --output $manifest > (Join-Path $OutputDirectory 'compose.stdout.log') 2> (Join-Path $OutputDirectory 'compose.stderr.log')
    $status = $LASTEXITCODE
    if ($status -ne 0) {
        throw "Windows bundle manifest composition failed (exit $status)"
    }
} finally {
    $receipt.Dispose()
}
$manifestSha = (Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash.ToLowerInvariant()

$preflight = @(& $ManifestTool check-package-inputs $manifest $PackageInputs --manifest-sha256 $manifestSha 2> (Join-Path $OutputDirectory 'preflight.stderr.log'))
$status = $LASTEXITCODE
if ($status -notin @(0, 3)) {
    throw "Windows bundle preflight failed (exit $status)"
}
$summary = ConvertFrom-Json -InputObject ($preflight -join [char]10)
if ($summary.manifest_sha256 -cne $manifestSha) {
    throw 'Windows bundle preflight returned a different manifest digest'
}
if ($status -eq 3) {
    if ($summary.artifact_coverage -cne 'incomplete' -or $summary.verified_package_images -ne 0 -or @($summary.blockers).Count -eq 0) {
        throw 'Invalid incomplete Windows bundle result'
    }
    'bundle_ready=false' | Out-File -LiteralPath $StepOutput -Encoding utf8 -Append
    @{ bundle_ready = $false; blockers = $summary.blockers } | ConvertTo-Json -Depth 5 -Compress
    # Only the product preparation step opts in. Keep synthetic runs out of its summary.
    if ($IsWindows -and $JobSummary -and $JobSummary -ne $StepOutput) {
        $outputGuard = $null
        try {
            $products = @(
                'civ6-autotest.exe', 'civ6-startup-diagnostics.exe', 'civ6-bootstrap-scene.exe',
                'civ6_native_bridge_rs.dll', 'civ6_bootstrap_rs.dll'
            )
            $details = @()
            foreach ($file in $products) {
                $items = @($summary.blockers | Where-Object { [object]::Equals($_.file, $file) })
                if ($items.Count -ne 1) { continue }
                $reason = $items[0].reason
                $statusText = if ([object]::Equals($reason, 'cargo_target_missing')) { 'Cargo target missing' }
                              elseif ([object]::Equals($reason, 'cargo_artifact_missing')) { 'Cargo output missing' }
                              elseif ([object]::Equals($reason, 'pe_verification_missing')) { 'PE verification missing' }
                              else { 'Verification incomplete' }
                $details += '- `{0}` — {1}' -f $file, $statusText
            }
            if ($details.Count -ne @($summary.blockers).Count) {
                $details += '- Additional verification details unavailable'
            }
            # OpenRead shares only reads on Windows. Keep the step output protected
            # through the append, even if the summary path is a hard link to it.
            $outputGuard = [IO.File]::OpenRead((Get-Item -LiteralPath $StepOutput -Force).FullName)
            @('**Windows product ZIP was not created.**', '') + $details |
                Out-File -LiteralPath $JobSummary -Encoding utf8 -Append
        } catch {
            Write-Warning 'Could not record the incomplete Windows ZIP in the job summary.' -WarningAction Continue
        } finally {
            if ($outputGuard) { $outputGuard.Dispose() }
        }
    }
    exit 0
}
if ($summary.artifact_coverage -cne 'all_roles_verified' -or $summary.verified_package_images -ne 5 -or @($summary.blockers).Count -ne 0) {
    throw 'Windows bundle preflight did not verify all five binaries'
}

$prepared = @(& $ManifestTool prepare-bundle $manifest $PackageInputs --manifest-sha256 $manifestSha --cargo-metadata $CargoMetadata --output $zip 2> (Join-Path $OutputDirectory 'prepare.stderr.log'))
$status = $LASTEXITCODE
if ($status -ne 0) {
    throw "Windows bundle preparation failed (exit $status)"
}
$summary = ConvertFrom-Json -InputObject ($prepared -join [char]10)
$sha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
$bytes = (Get-Item -LiteralPath $zip).Length
if ($summary.manifest_sha256 -cne $manifestSha -or $summary.artifact_coverage -cne 'all_roles_verified' -or $summary.zip_entries -ne 7 -or $summary.zip.sha256 -cne $sha -or $summary.zip.bytes -ne $bytes) {
    throw 'Prepared Windows ZIP did not match its receipt'
}
@('bundle_ready=true', "bundle_sha256=$sha", "manifest_sha256=$manifestSha") | Out-File -LiteralPath $StepOutput -Encoding utf8 -Append
@{ bundle_ready = $true; zip_entries = 7; sha256 = $sha; bytes = $bytes } | ConvertTo-Json -Compress
exit 0
