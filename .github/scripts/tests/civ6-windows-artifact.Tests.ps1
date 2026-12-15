$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'The Windows artifact output tests require Windows' }

# The regression observes the file ID and share modes without renaming or deleting any input.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class Civ6ArtifactOutputTests
{
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandleEx(
        SafeFileHandle file, int informationClass, [Out] byte[] buffer, uint length);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern SafeFileHandle CreateFileW(
        string path, uint access, uint share, IntPtr security, uint creation, uint flags, IntPtr template);

    public static string GetIdentity(SafeFileHandle file)
    {
        const int FileIdInfo = 18;
        byte[] identity = new byte[24]; // VolumeSerialNumber and 128-bit FileId.
        if (!GetFileInformationByHandleEx(file, FileIdInfo, identity, (uint)identity.Length))
            throw new Win32Exception(Marshal.GetLastWin32Error());
        return Convert.ToHexString(identity);
    }

    public static int ProbeDeleteAccess(string path)
    {
        const uint DeleteAccess = 0x10000;
        const uint ShareAll = 7;
        const uint OpenExisting = 3;
        var handle = CreateFileW(path, DeleteAccess, ShareAll, IntPtr.Zero, OpenExisting, 0, IntPtr.Zero);
        int error = handle.IsInvalid ? Marshal.GetLastWin32Error() : 0;
        handle.Dispose();
        return error;
    }
}
'@


$scriptDir = Split-Path -Parent $PSScriptRoot
$producer = Join-Path $scriptDir 'civ6-verify-windows-artifact.ps1'
$consumer = Join-Path $scriptDir 'civ6-receive-windows-artifact.ps1'
$api = 'https://api.github.com/repos/AutoDevJapan/civ6-banseiki'
$runUri = "$api/actions/runs/12345"
$attemptUri = "$runUri/attempts/2"
$artifactUri = "$api/actions/artifacts/721"
$listUri = "$runUri/artifacts?name=civ6-windows-product.zip&per_page=100"
$sourceSha = '0123456789012345678901234567890123456789'
$repositoryId = 1392152644
$zipName = 'civ6-windows-product.zip'
$stepNames = @(
    'Prepare Windows product bundle',
    'Stage verified Windows ZIP for Actions',
    'Retain the verified Windows product ZIP',
    'Verify Windows artifact readback'
)
$tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).ProviderPath
$scratch = Join-Path $tempRoot ('civ6-artifact-test-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null

function New-SyntheticZip([string] $Path, [string] $FirstEntry) {
    $zip = [IO.Compression.ZipFile]::Open($Path, 'Create')
    try {
        foreach ($name in @('civ6-autotest.exe','civ6-startup-diagnostics.exe','civ6-bootstrap-scene.exe',
                            'civ6_native_bridge_rs.dll','civ6_bootstrap_rs.dll','manifest.json','cargo-artifacts.json')) {
            $entry = $zip.CreateEntry($name, 'NoCompression')
            $entry.LastWriteTime = [DateTimeOffset]'2020-01-01T00:00:00Z'
            $data = if ($name -ceq 'civ6-autotest.exe') { $FirstEntry } else { '{}' }
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write($data) } finally { $writer.Dispose() }
        }
    } finally {
        $zip.Dispose()
    }
}

function Invoke-RestMethod {
    param([string] $Uri, [hashtable] $Headers, [int] $MaximumRedirection,
          [int] $MaximumRetryCount, [int] $RetryIntervalSec, [int] $TimeoutSec,
          [string] $Method = 'Get')
    if ($Method -cne 'Get' -or $MaximumRedirection -ne 0 -or
        $Headers['X-GitHub-Api-Version'] -cne '2026-03-10' -or
        $Headers.Accept -cne 'application/vnd.github+json' -or
        $Headers.Authorization -cne 'Bearer synthetic-actions-read-token') {
        throw 'Unexpected request method, API version, redirect or authentication'
    }
    if ($mock.scenario -and $Headers['Cache-Control'] -cne 'no-cache') {
        throw 'The receiver did not request fresh metadata'
    }
    $mock.calls.Add($Uri)
    switch -CaseSensitive ($Uri) {
        $runUri {
            $mock.latestReads++
            if ($mock.scenario -ceq 'previous-attempt-completed' -or
                ($mock.scenario -ceq 'new-attempt-during-copy' -and $mock.latestReads -gt 1)) {
                $run = $mock.run.Clone()
                $run.run_attempt = 3
                return [pscustomobject]$run
            }
            if ($mock.scenario -ceq 'cancelled-during-copy' -and $mock.latestReads -gt 1) {
                $run = $mock.run.Clone()
                $run.conclusion = 'cancelled'
                return [pscustomobject]$run
            }
            if ($IsWindows -and $mock.scenario -ceq 'verified-main-dispatch' -and $mock.latestReads -gt 1) {
                $staged = @(Get-ChildItem -LiteralPath (Split-Path -Parent $destination) -File)
                if ($staged.Count -ne 1) { throw 'Expected exactly one local staging file' }
                foreach ($heldPath in @($inputZip, $staged[0].FullName)) {
                    try {
                        $writer = [IO.File]::Open($heldPath, 'Open', 'Write', [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
                        $writer.Dispose()
                    } catch [IO.IOException] {
                        $mock.blockedWriters++
                    }
                }
                if ($mock.blockedWriters -ne 2) { throw 'The verified ZIP admitted a concurrent writer' }
                $mock.stagedFileId = [Civ6ArtifactOutputTests]::GetIdentity($copy.SafeFileHandle)
                $accessProbe = [Civ6ArtifactOutputTests]::ProbeDeleteAccess($staged[0].FullName)
                $mock.deleteAccessBlocked = $accessProbe -eq 32
                if (!$mock.deleteAccessBlocked) {
                    throw "The held staging file permitted delete access (Win32 probe result $accessProbe)"
                }
            }
            if ($mock.scenario -ceq 'destination-created-during-copy' -and $mock.latestReads -gt 1) {
                [IO.File]::WriteAllText($destination, 'owned by consumer')
            }
            return [pscustomobject]$mock.run
        }
        $attemptUri {
            $run = $mock.run.Clone()
            if ($mock.scenario -ceq 'other-attempt') { $run.run_attempt = 1 }
            return [pscustomobject]$run
        }
        "$attemptUri/jobs?per_page=100" { return @{jobs=@($mock.job)} }
        $artifactUri {
            $mock.artifactReads++
            if ($mock.scenario -ceq 'digest-changed-during-copy' -and $mock.artifactReads -gt 1) {
                $mock.artifact.digest = 'sha256:' + ('0' * 64)
            }
            if ($mock.scenario -ceq 'artifact-readback-404' -or
                ($mock.scenario -ceq 'artifact-deleted-during-copy' -and $mock.artifactReads -gt 1)) {
                throw 'Mock HTTP 404'
            }
            return [pscustomobject]$mock.artifact
        }
        $listUri {
            $items = @([pscustomobject]@{id=721;name=$zipName})
            if ($mock.scenario -ceq 'only-other-artifact-in-list') { $items[0].id = 720 }
            if ($mock.scenario -ceq 'another-product-zip-in-run') {
                $items += [pscustomobject]@{id=720;name=$zipName}
            }
            return [pscustomobject]@{total_count=$items.Count;artifacts=$items}
        }
        default { throw "Unexpected metadata URI $Uri" }
    }
}

try {
    $normalZip = Join-Path $scratch 'synthetic.zip'
    $changedZip = Join-Path $scratch 'different.zip'
    New-SyntheticZip $normalZip 'sdk-A'
    New-SyntheticZip $changedZip 'sdk-B'
    $sha = (Get-FileHash -LiteralPath $normalZip -Algorithm SHA256).Hash.ToLowerInvariant()
    $bytes = (Get-Item -LiteralPath $normalZip).Length
    if ((Get-Item -LiteralPath $changedZip).Length -ne $bytes -or
        (Get-FileHash -LiteralPath $changedZip -Algorithm SHA256).Hash.ToLowerInvariant() -ceq $sha) {
        throw 'The substitution fixture must differ at the same size'
    }
    $started = '2026-01-01T01:00:00Z'
    $created = '2026-01-01T01:01:00Z'
    $completed = '2026-01-01T01:02:00Z'
    $expires = [DateTimeOffset]::UtcNow.AddDays(2).ToString('o')
    $env:GITHUB_REPOSITORY = 'AutoDevJapan/civ6-banseiki'
    $env:GITHUB_REPOSITORY_ID = [string]$repositoryId
    $env:GITHUB_REF = 'refs/heads/main'
    $env:GITHUB_EVENT_NAME = 'push'
    $env:GITHUB_SHA = $sourceSha
    $env:GITHUB_RUN_ID = '12345'
    $env:GITHUB_RUN_ATTEMPT = '2'
    $env:GITHUB_STEP_SUMMARY = Join-Path $scratch 'producer-summary.md'
    $env:GITHUB_TOKEN = 'synthetic-actions-read-token'

    $mock = @{
        calls=[Collections.Generic.List[string]]::new(); scenario=''; latestReads=0; artifactReads=0
        run=@{
            id=12345;run_attempt=2;repository=@{id=$repositoryId};head_repository=@{id=$repositoryId}
            workflow_id=372747665;path='.github/workflows/rust.yml';head_branch='main'
            event='push';head_sha=$sourceSha;status='completed';conclusion='success'
        }
        job=[pscustomobject]@{
            id=991;run_id=12345;run_attempt=2;name='test (windows-latest)';head_sha=$sourceSha
            check_run_url="$api/check-runs/8080";status='completed';conclusion='success'
            started_at=$started;completed_at=$completed
            steps=@(foreach ($stepName in $stepNames) {
                [pscustomobject]@{name=$stepName;status='completed';conclusion='success'}
            })
        }
        artifact=@{
            id=721;name=$zipName;expired=$false;expires_at=$expires;created_at=$created
            size_in_bytes=$bytes;digest="sha256:$sha"
            workflow_run=@{
                id=12345;repository_id=$repositoryId;head_repository_id=$repositoryId
                head_branch='main';head_sha=$sourceSha
            }
        }
    }

    $producerJson = & $producer -ArtifactId 721 -UploadDigest $sha -BundleSha256 $sha -BundleBytes $bytes -CheckRunId 8080
    $receipt = ConvertFrom-Json -InputObject $producerJson -AsHashtable
    $expectedProducerCalls = "$artifactUri|$attemptUri/jobs?per_page=100"
    if (($mock.calls -join '|') -cne $expectedProducerCalls -or $receipt.artifact_id -ne 721 -or
        $receipt.job_id -ne 991 -or $receipt.check_run_id -ne 8080 -or
        ![IO.File]::ReadAllText($env:GITHUB_STEP_SUMMARY).Contains($producerJson)) {
        throw 'The existing producer invocation or receipt has changed'
    }
    $original = @{run=$mock.run;job=$mock.job;artifact=$mock.artifact;receipt=$receipt} | ConvertTo-Json -Depth 10 -Compress

    $cases = [ordered]@{
        'verified-main-push' = ''
        'verified-main-dispatch' = ''
        'verified-unicode-destination' = ''
        'public-download-exists-but-receipt-missing' = 'receipt is required'
        'receipt-for-other-source' = 'receipt differs'
        'receipt-for-other-run' = 'receipt differs'
        'failed-run' = 'workflow attempt is stale'
        'cancelled-after-producer-readback' = 'workflow attempt is stale'
        'in-progress-run' = 'workflow attempt is stale'
        'other-workflow' = 'workflow attempt is stale'
        'pull-request-run' = 'workflow attempt is stale'
        'other-attempt' = 'workflow attempt is stale'
        'other-check-run' = 'job readback differs'
        'same-check-run-other-job-id' = 'Windows job in this attempt did not succeed'
        'skipped-readback-step' = 'Missing successful Windows producer step'
        'artifact-readback-404' = 'Mock HTTP 404'
        'other-artifact-id' = 'artifact readback differs'
        'artifact-from-other-run' = 'artifact readback differs'
        'release-asset-same-name-digest-and-size' = 'artifact readback differs'
        'server-sha-mismatch' = 'artifact readback differs'
        'expired-artifact' = 'artifact readback differs'
        'another-product-zip-in-run' = 'exactly one product ZIP'
        'same-size-download-changed' = 'Received ZIP bytes do not match'
        'previous-attempt-completed' = 'workflow attempt is stale'
        'later-job-with-old-artifact' = 'artifact was created outside the verified job'
        'new-attempt-during-copy' = 'workflow attempt is stale'
        'artifact-deleted-during-copy' = 'Mock HTTP 404'
        'receipt-for-other-repository' = 'receipt differs'
        'fork-head-repository' = 'workflow attempt is stale'
        'other-workflow-path-with-same-id' = 'workflow attempt is stale'
        'wrong-job-attempt' = 'Windows job in this attempt did not succeed'
        'archive-format-added-wrapper' = 'received Windows ZIP size differs'
        'destination-already-exists' = 'destination already exists'
        'destination-created-during-copy' = 'already exists'
        'digest-changed-during-copy' = 'artifact readback differs'
        'job-cancelled' = 'Windows job in this attempt did not succeed'
        'cancelled-during-copy' = 'workflow attempt is stale'
        'receipt-name-without-artifact-id' = 'receipt differs'
        'only-other-artifact-in-list' = 'exactly one product ZIP'
    }

    $results = foreach ($case in $cases.Keys) {
        $mock = ConvertFrom-Json -InputObject $original -AsHashtable
        $mock.calls = [Collections.Generic.List[string]]::new()
        $mock.scenario = $case
        $mock.latestReads = 0
        $mock.artifactReads = 0
        $mock.blockedWriters = 0
        $mock.stagedFileId = ''
        $mock.deleteAccessBlocked = $false
        $sameFileId = $false
        $testReceipt = Join-Path $scratch "$case.json"
        $outDir = Join-Path $scratch $case
        New-Item -ItemType Directory -Path $outDir | Out-Null
        $fileName = if ($case -ceq 'verified-unicode-destination') { "verified-$([char]0x96ea).zip" } else { 'verified.zip' }
        $destination = Join-Path $outDir $fileName
        $inputZip = $normalZip
        switch ($case) {
            'verified-main-dispatch' { $mock.run.event='workflow_dispatch' }
            'receipt-for-other-source' { $mock.receipt.source_sha='e'*40 }
            'receipt-for-other-run' { $mock.receipt.run_id=12344 }
            'failed-run' { $mock.run.conclusion='failure' }
            'cancelled-after-producer-readback' { $mock.run.conclusion='cancelled' }
            'in-progress-run' { $mock.run.status='in_progress'; $mock.run.conclusion=$null }
            'other-workflow' { $mock.run.workflow_id=1 }
            'pull-request-run' { $mock.run.event='pull_request' }
            'other-check-run' { $mock.job.check_run_url="$api/check-runs/8081" }
            'same-check-run-other-job-id' { $mock.job.id=992 }
            'skipped-readback-step' { $mock.job.steps[-1].conclusion='skipped' }
            'other-artifact-id' { $mock.artifact.id=720 }
            'artifact-from-other-run' { $mock.artifact.workflow_run.id=12344 }
            'release-asset-same-name-digest-and-size' { $mock.artifact.Remove('workflow_run') }
            'server-sha-mismatch' { $mock.artifact.digest='sha256:'+('0'*64) }
            'expired-artifact' { $mock.artifact.expired=$true }
            'same-size-download-changed' { $inputZip=$changedZip }
            'later-job-with-old-artifact' { $mock.artifact.created_at='2026-01-01T00:01:00Z' }
            'receipt-for-other-repository' { $mock.receipt.repository_id=1 }
            'fork-head-repository' { $mock.run.head_repository.id=1 }
            'other-workflow-path-with-same-id' { $mock.run.path='.github/workflows/another.yml' }
            'wrong-job-attempt' { $mock.job.run_attempt=1 }
            'archive-format-added-wrapper' {
                $inputZip = Join-Path $scratch 'wrapped.zip'
                $wrapper = [IO.Compression.ZipFile]::Open($inputZip, 'Create')
                try {
                    [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($wrapper,$normalZip,$zipName,'NoCompression')
                } finally {
                    $wrapper.Dispose()
                }
            }
            'destination-already-exists' { [IO.File]::WriteAllText($destination,'owned by consumer') }
            'job-cancelled' { $mock.job.conclusion='cancelled' }
            'receipt-name-without-artifact-id' { $mock.receipt.Remove('artifact_id') }
        }
        if ($case -cne 'public-download-exists-but-receipt-missing') {
            $mock.receipt | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $testReceipt -Encoding utf8
        }

        $diagnostic = ''
        $accepted = $null
        $params = @{
            ReceiptPath=$testReceipt;ZipPath=$inputZip;RunId=12345;RunAttempt=2
            SourceSha=$sourceSha;OutputPath=$destination
        }
        try {
            $accepted = & $consumer @params
        } catch {
            $diagnostic = $_.Exception.Message
        }
        $expected = $cases[$case]
        $createdOutput = Test-Path -LiteralPath $destination -PathType Leaf
        if (!$expected) {
            if ($diagnostic) { throw "Valid case failed: $case $diagnostic" }
            $result = $accepted | ConvertFrom-Json
            if ($diagnostic -or !$createdOutput -or $result.zip_path -cne $destination -or
                $result.repository_id -ne $repositoryId -or $result.workflow_id -ne 372747665 -or
                $result.run_id -ne 12345 -or $result.run_attempt -ne 2 -or $result.job_id -ne 991 -or
                $result.check_run_id -ne 8080 -or $result.artifact_id -ne 721 -or $result.source_sha -cne $sourceSha -or
                $result.server_digest -cne "sha256:$sha" -or
                (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash.ToLowerInvariant() -cne $sha -or
                ($mock.calls -join '|') -cne "$runUri|$attemptUri|$attemptUri/jobs?per_page=100|$artifactUri|$listUri|$artifactUri|$runUri") {
                throw "Valid case failed: $case $diagnostic"
            }
            if ($case -ceq 'verified-main-dispatch') {
                $finalFile = [IO.File]::Open($destination, 'Open', 'Read', 'Read')
                try {
                    $sameFileId = $mock.stagedFileId -ceq [Civ6ArtifactOutputTests]::GetIdentity($finalFile.SafeFileHandle)
                } finally {
                    $finalFile.Dispose()
                }
                if (!$sameFileId -or !$mock.deleteAccessBlocked) {
                    throw 'The published name does not refer to the verified Windows file object'
                }
            }
        } else {
            $existing = $case -cin @('destination-already-exists','destination-created-during-copy')
            if (!$diagnostic.Contains($expected) -or $null -ne $accepted -or $createdOutput -ne $existing -or
                ($existing -and [IO.File]::ReadAllText($destination) -cne 'owned by consumer')) {
                throw "Unexpected failure result for $case ($diagnostic)"
            }
        }
        $visible = @(Get-ChildItem -LiteralPath $outDir -Force)
        if ($visible.Count -ne [int]$createdOutput -or
            (Get-FileHash -LiteralPath $normalZip -Algorithm SHA256).Hash.ToLowerInvariant() -cne $sha) {
            throw "A temporary file remained or the original ZIP changed for $case"
        }
        if ($case -cin @('public-download-exists-but-receipt-missing','receipt-name-without-artifact-id') -and $mock.calls.Count) {
            throw 'The receiver attempted a lookup without a complete receipt'
        }
        [pscustomobject]@{
            case=$case;accepted=(!$expected);metadataGets=$mock.calls.Count;blockedWriters=$mock.blockedWriters
            verifiedSameFileId=$sameFileId;deleteAccessBlocked=$mock.deleteAccessBlocked;diagnostic=$diagnostic
        }
    }
    # Compare two separate files with identical bytes. Neither path is changed
    # before the identity check. Cleanup must remove only the held staging file.
    $sameBytesPath = Join-Path $scratch 'same-bytes.zip'
    $identityStagePath = Join-Path $scratch 'identity-check.part'
    [IO.File]::Copy($normalZip, $sameBytesPath)
    $exclusiveError = 0
    try {
        $collision = [Civ6WindowsArtifactOutput]::CreateExclusive($sameBytesPath)
        try { throw 'The staging file was created over an existing path' }
        finally { $collision.Dispose() }
    } catch [ComponentModel.Win32Exception] {
        $exclusiveError = $_.Exception.GetBaseException().NativeErrorCode
    }
    if ($exclusiveError -notin @(80, 183)) { throw 'An existing staging path did not produce a collision' }

    $identityStage = [Civ6WindowsArtifactOutput]::CreateExclusive($identityStagePath)
    $identityError = ''
    try {
        $sourceStream = [IO.File]::OpenRead($normalZip)
        try {
            $sourceStream.CopyTo($identityStage.Stream)
        } finally {
            $sourceStream.Dispose()
        }
        $identityStage.Stream.Position = 0
        if ((Get-FileHash -InputStream $identityStage.Stream -Algorithm SHA256).Hash.ToLowerInvariant() -cne $sha) {
            throw 'The identity test requires matching bytes in separate files'
        }
        try {
            $identityStage.ConfirmIdentity($sameBytesPath)
        } catch [IO.IOException] {
            $identityError = $_.Exception.GetBaseException().Message
        }
    } finally {
        $identityStage.Dispose()
    }
    if ($identityError -cne 'The final Windows ZIP path does not name the verified file' -or
        (Test-Path -LiteralPath $identityStagePath) -or
        (Get-FileHash -LiteralPath $sameBytesPath -Algorithm SHA256).Hash.ToLowerInvariant() -cne $sha) {
        throw 'A distinct same-byte file was accepted or the wrong file was cleaned up'
    }
    [ordered]@{
        passed=@($results).Count;accepted=@($results|Where-Object accepted).Count;cases=@($results)
        separateSameBytesRejected=$true;identityFailureRemovedOnlyStagingFile=$true
        exclusiveCreatePreservedExistingFile=$true
    } | ConvertTo-Json -Depth 5
} finally {
    $scratchItem = Get-Item -LiteralPath $scratch
    if ($scratchItem.Parent.FullName -ne [IO.Path]::TrimEndingDirectorySeparator($tempRoot) -or
        $scratchItem.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Refusing to clean an unexpected test directory'
    }
    [IO.Directory]::Delete($scratchItem.FullName, $true)
}
