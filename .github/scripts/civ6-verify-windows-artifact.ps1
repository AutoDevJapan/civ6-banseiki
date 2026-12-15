[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $ArtifactId,
    [Parameter(Mandatory)][string] $UploadDigest,
    [Parameter(Mandatory)][string] $BundleSha256,
    [Parameter(Mandatory)][long] $BundleBytes,
    [Parameter(Mandatory)][string] $CheckRunId
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_REPOSITORY -cne 'AutoDevJapan/civ6-banseiki' -or
    $env:GITHUB_REPOSITORY_ID -cne '1392152644' -or
    $env:GITHUB_REF -cne 'refs/heads/main' -or
    $env:GITHUB_EVENT_NAME -cnotin @('push', 'workflow_dispatch') -or
    $env:GITHUB_SHA -cnotmatch '^[0-9a-f]{40}$' -or
    $env:GITHUB_RUN_ID -notmatch '^[1-9][0-9]*$' -or
    $env:GITHUB_RUN_ATTEMPT -notmatch '^[1-9][0-9]*$' -or
    $ArtifactId -notmatch '^[1-9][0-9]*$' -or $CheckRunId -notmatch '^[1-9][0-9]*$' -or
    $BundleSha256 -cnotmatch '^[0-9a-f]{64}$' -or $BundleBytes -lt 1) {
    throw 'Missing official Windows product ZIP publication identity'
}
if ($UploadDigest -cne $BundleSha256 -and $UploadDigest -cne "sha256:$BundleSha256") {
    throw 'Upload digest differs from the verified Windows product ZIP digest'
}

$api = 'https://api.github.com/repos/AutoDevJapan/civ6-banseiki'
$run = $env:GITHUB_RUN_ID
$attempt = $env:GITHUB_RUN_ATTEMPT
$request = @{
    Headers = @{
        Accept = 'application/vnd.github+json'
        'X-GitHub-Api-Version' = '2026-03-10'
        Authorization = "Bearer $env:GITHUB_TOKEN"
    }
    MaximumRedirection = 0
    MaximumRetryCount = 3
    RetryIntervalSec = 2
    TimeoutSec = 15
}
. "$PSScriptRoot/civ6-windows-artifact-evidence.ps1"
$artifact = Get-Civ6WindowsArtifact $api $request $ArtifactId $run $env:GITHUB_SHA "sha256:$BundleSha256" $BundleBytes
$job = Get-Civ6WindowsArtifactJob $api $request $run $attempt $CheckRunId $env:GITHUB_SHA

$verified = [ordered]@{
    repository_id = 1392152644
    run_id = [long]$run
    run_attempt = [int]$attempt
    job_id = $job.id
    check_run_id = [long]$CheckRunId
    source_sha = $env:GITHUB_SHA
    run_url = "https://github.com/AutoDevJapan/civ6-banseiki/actions/runs/$run"
    job_url = "https://github.com/AutoDevJapan/civ6-banseiki/actions/runs/$run/job/$($job.id)"
    artifact_url = "https://github.com/AutoDevJapan/civ6-banseiki/actions/runs/$run/artifacts/$ArtifactId"
    artifact_id = $artifact.id
    artifact_name = $artifact.name
    server_digest = $artifact.digest
    size_in_bytes = $artifact.size_in_bytes
    expires_at = $artifact.expires_at
}
$json = $verified | ConvertTo-Json -Depth 4
$fence = [string][char]96 * 3
@('## Verified Windows product ZIP', '', ($fence + 'json'), $json, $fence) |
    Out-File -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 -Append
$json
