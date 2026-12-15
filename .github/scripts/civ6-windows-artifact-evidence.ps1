function Get-Civ6WindowsArtifact(
    [string] $Api, [hashtable] $Request, [string] $ArtifactId, [string] $RunId,
    [string] $SourceSha, [string] $Digest, [long] $Size
) {
    $artifact = Invoke-RestMethod @Request -Uri "$Api/actions/artifacts/$ArtifactId"
    if ([string]$artifact.id -cne $ArtifactId -or $artifact.name -cne 'civ6-windows-product.zip' -or
        $artifact.expired -ne $false -or !$artifact.expires_at -or $artifact.size_in_bytes -ne $Size -or
        [string]$artifact.workflow_run.id -cne $RunId -or
        [string]$artifact.workflow_run.repository_id -cne '1392152644' -or
        [string]$artifact.workflow_run.head_repository_id -cne '1392152644' -or
        $artifact.workflow_run.head_branch -cne 'main' -or
        $artifact.workflow_run.head_sha -cne $SourceSha -or $artifact.digest -cne $Digest) {
        throw 'Actions artifact readback differs from the verified run, source or ZIP digest'
    }
    $artifact
}

function Get-Civ6WindowsArtifactJob(
    [string] $Api, [hashtable] $Request, [string] $RunId, [string] $Attempt,
    [string] $CheckRunId, [string] $SourceSha
) {
    $jobs = Invoke-RestMethod @Request -Uri "$Api/actions/runs/$RunId/attempts/$Attempt/jobs?per_page=100"
    $job = @($jobs.jobs | Where-Object check_run_url -CEQ "$Api/check-runs/$CheckRunId")
    if ($job.Count -ne 1 -or [string]$job[0].id -notmatch '^[1-9][0-9]*$' -or
        [string]$job[0].run_id -cne $RunId -or $job[0].head_sha -cne $SourceSha -or
        $job[0].name -cne 'test (windows-latest)') {
        throw 'Actions job readback differs from the current Windows job'
    }
    $job[0]
}
