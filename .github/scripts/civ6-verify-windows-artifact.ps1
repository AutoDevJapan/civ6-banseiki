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
$artifact = Invoke-RestMethod @request -Uri "$api/actions/artifacts/$ArtifactId"
if ([string]$artifact.id -cne $ArtifactId -or $artifact.name -cne 'civ6-windows-product.zip' -or
    $artifact.expired -ne $false -or !$artifact.expires_at -or $artifact.size_in_bytes -ne $BundleBytes -or
    [string]$artifact.workflow_run.id -cne $run -or
    [string]$artifact.workflow_run.repository_id -cne '1392152644' -or
    [string]$artifact.workflow_run.head_repository_id -cne '1392152644' -or
    $artifact.workflow_run.head_branch -cne 'main' -or
    $artifact.workflow_run.head_sha -cne $env:GITHUB_SHA -or
    $artifact.digest -cne "sha256:$BundleSha256") {
    throw 'Actions artifact readback differs from the verified run, source or ZIP digest'
}

$jobs = Invoke-RestMethod @request -Uri "$api/actions/runs/$run/attempts/$attempt/jobs?per_page=100"
$job = @($jobs.jobs | Where-Object check_run_url -CEQ "$api/check-runs/$CheckRunId")
if ($job.Count -ne 1 -or [string]$job[0].id -notmatch '^[1-9][0-9]*$' -or
    [string]$job[0].run_id -cne $run -or $job[0].head_sha -cne $env:GITHUB_SHA -or
    $job[0].name -cne 'test (windows-latest)') {
    throw 'Actions job readback differs from the current Windows job'
}

$verified = [ordered]@{
    repository_id = 1392152644
    run_id = [long]$run
    run_attempt = [int]$attempt
    job_id = $job[0].id
    check_run_id = [long]$CheckRunId
    source_sha = $env:GITHUB_SHA
    run_url = "https://github.com/AutoDevJapan/civ6-banseiki/actions/runs/$run"
    job_url = "https://github.com/AutoDevJapan/civ6-banseiki/actions/runs/$run/job/$($job[0].id)"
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
