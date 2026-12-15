<#
.SYNOPSIS
Accepts an existing Windows ZIP after independently checking its completed Actions run on Windows.
.DESCRIPTION
Use the JSON from the successful Windows producer job summary as the receipt. Select
the expected run, attempt and source independently, and download the ZIP by the
receipt's artifact ID. Use a destination in a directory controlled by the consumer.
The script uses GitHub Actions metadata GETs and copies the verified bytes locally.
The output identity is fixed during the handoff. Use the returned digest if you
open the output later from a directory whose contents may have changed.
GITHUB_TOKEN, when supplied, needs read access to Actions only.
.EXAMPLE
./civ6-receive-windows-artifact.ps1 -ReceiptPath ./receipt.json -ZipPath ./received.zip `
    -RunId 12345 -RunAttempt 1 -SourceSha 0123456789012345678901234567890123456789 `
    -OutputPath ./verified.zip
#>
#Requires -Version 7.2
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $ReceiptPath,
    [Parameter(Mandatory)][string] $ZipPath,
    [Parameter(Mandatory)][ValidateRange(1, [long]::MaxValue)][long] $RunId,
    [Parameter(Mandatory)][ValidateRange(1, [int]::MaxValue)][int] $RunAttempt,
    [Parameter(Mandatory)][ValidateScript({ $_ -cmatch '^[0-9a-f]{40}\z' })][string] $SourceSha,
    [Parameter(Mandatory)][string] $OutputPath
)

$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Receiving a Windows artifact requires PowerShell on Windows' }
. "$PSScriptRoot/civ6-windows-artifact-evidence.ps1"

$repository = 'AutoDevJapan/civ6-banseiki'
$repositoryId = '1392152644'
$workflowId = 372747665
$workflow = '.github/workflows/rust.yml'
$api = "https://api.github.com/repos/$repository"
$runUri = "$api/actions/runs/$RunId"
$attemptUri = "$runUri/attempts/$RunAttempt"
$zipName = 'civ6-windows-product.zip'
# The producer stores five images and two JSON files. Allow room for ZIP headers.
$maxZipBytes = 5 * 128MB + 2 * 16MB + 1MB

$inputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ReceiptPath)
if (!(Test-Path -LiteralPath $inputPath -PathType Leaf)) {
    throw 'A verified Windows artifact receipt is required'
}
$receiptFile = [IO.File]::Open($inputPath, 'Open', 'Read', 'Read')
try {
    if ($receiptFile.Length -lt 1 -or $receiptFile.Length -gt 16KB) {
        throw 'Invalid Windows artifact receipt length'
    }
    $reader = [IO.StreamReader]::new($receiptFile, [Text.UTF8Encoding]::new($false, $true))
    try {
        $receipt = ConvertFrom-Json -InputObject $reader.ReadToEnd() -AsHashtable -NoEnumerate
    } finally {
        $reader.Dispose()
    }
} finally {
    $receiptFile.Dispose()
}
if ($receipt -isnot [Collections.IDictionary] -or
    [string]$receipt.repository_id -cne $repositoryId -or [string]$receipt.run_id -cne [string]$RunId -or
    [string]$receipt.run_attempt -cne [string]$RunAttempt -or [string]$receipt.source_sha -cne $SourceSha -or
    [string]$receipt.job_id -cnotmatch '^[1-9][0-9]*\z' -or
    [string]$receipt.check_run_id -cnotmatch '^[1-9][0-9]*\z' -or
    [string]$receipt.artifact_id -cnotmatch '^[1-9][0-9]*\z' -or
    [string]$receipt.artifact_name -cne $zipName -or $receipt.server_digest -isnot [string] -or
    $receipt.server_digest -cnotmatch '^sha256:[0-9a-f]{64}\z') {
    throw 'Windows artifact receipt differs from the selected run, attempt or source'
}
$size = [long]0
if (![long]::TryParse([string]$receipt.size_in_bytes, [ref]$size) -or $size -lt 1 -or $size -gt $maxZipBytes) {
    throw 'Invalid Windows artifact size in receipt'
}
$artifactId = [string]$receipt.artifact_id
$inputZip = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ZipPath)

$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
$parent = [IO.Path]::GetDirectoryName($destination)
if (![IO.Directory]::Exists($parent)) {
    throw 'The output directory must already exist'
}
if (Test-Path -LiteralPath $destination) {
    throw 'The verified ZIP destination already exists'
}

$request = @{
    Headers = @{
        Accept = 'application/vnd.github+json'
        'X-GitHub-Api-Version' = '2026-03-10'
        'Cache-Control' = 'no-cache'
    }
    MaximumRedirection = 0
    TimeoutSec = 15
    Method = 'Get'
}
if ($env:GITHUB_TOKEN) {
    $request.Headers.Authorization = "Bearer $env:GITHUB_TOKEN"
}

function Confirm-SelectedRun([string] $Uri) {
    $run = Invoke-RestMethod @request -Uri $Uri
    if ([string]$run.id -cne [string]$RunId -or [string]$run.run_attempt -cne [string]$RunAttempt -or
        [string]$run.repository.id -cne $repositoryId -or [string]$run.head_repository.id -cne $repositoryId -or
        [string]$run.workflow_id -cne [string]$workflowId -or
        $run.path -cnotin @($workflow, "$workflow@main", "$workflow@refs/heads/main") -or
        $run.head_branch -cne 'main' -or $run.head_sha -cne $SourceSha -or
        $run.event -cnotin @('push', 'workflow_dispatch') -or
        $run.status -cne 'completed' -or $run.conclusion -cne 'success') {
        throw 'The selected main workflow attempt is stale, ineligible or unsuccessful'
    }
}

Confirm-SelectedRun $runUri
Confirm-SelectedRun $attemptUri
$job = Get-Civ6WindowsArtifactJob $api $request $RunId $RunAttempt $receipt.check_run_id $SourceSha
if ([string]$job.id -cne [string]$receipt.job_id -or
    ($null -ne $job.run_attempt -and [string]$job.run_attempt -cne [string]$RunAttempt) -or
    $job.status -cne 'completed' -or $job.conclusion -cne 'success') {
    throw 'The Windows job in this attempt did not succeed or differs from the receipt'
}
$steps = @(
    'Prepare Windows product bundle',
    'Stage verified Windows ZIP for Actions',
    'Retain the verified Windows product ZIP',
    'Verify Windows artifact readback'
)
foreach ($stepName in $steps) {
    $step = @($job.steps | Where-Object name -CEQ $stepName)
    if ($step.Count -ne 1 -or $step[0].status -cne 'completed' -or $step[0].conclusion -cne 'success') {
        throw "Missing successful Windows producer step: $stepName"
    }
}

$artifact = Get-Civ6WindowsArtifact $api $request $artifactId $RunId $SourceSha $receipt.server_digest $size
$expires = [DateTimeOffset]$artifact.expires_at
if (!$receipt.expires_at -or $expires -le [DateTimeOffset]::UtcNow -or
    $expires -ne [DateTimeOffset]$receipt.expires_at) {
    throw 'The Windows artifact expiry is stale or differs from the receipt'
}
# The artifact API has no attempt or job ID. Reject artifacts created outside the
# Windows job as well as IDs that differ from the job's trusted receipt.
if (!$artifact.created_at -or !$job.started_at -or !$job.completed_at) {
    throw 'Missing Windows artifact or job timestamps'
}
$created = [DateTimeOffset]$artifact.created_at
if ($created -lt [DateTimeOffset]$job.started_at -or $created -gt [DateTimeOffset]$job.completed_at) {
    throw 'The Windows artifact was created outside the verified job'
}
$listed = Invoke-RestMethod @request -Uri "$runUri/artifacts?name=$zipName&per_page=100"
$matchingArtifacts = @($listed.artifacts)
if ($listed.total_count -ne 1 -or $matchingArtifacts.Count -ne 1 -or
    [string]$matchingArtifacts[0].id -cne $artifactId -or $matchingArtifacts[0].name -cne $zipName) {
    throw 'The run does not contain exactly one product ZIP matching the receipt'
}

# Rename and discard the object held by the verification handle, without looking
# up its temporary pathname again. The handle denies read, write and delete sharing.
if (!('Civ6WindowsArtifactOutput' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public sealed class Civ6WindowsArtifactOutput : IDisposable
{
    private const int FileRenameInfo = 3;
    private const int FileDispositionInfo = 4;
    private const int FileIdInfo = 18;

    private readonly SafeFileHandle handle;
    private bool published;
    public FileStream Stream { get; }

    private Civ6WindowsArtifactOutput(SafeFileHandle handle)
    {
        this.handle = handle;
        Stream = new FileStream(handle, FileAccess.ReadWrite);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct RenameInfo
    {
        public uint Flags;
        public IntPtr RootDirectory;
        public uint FileNameLength;
        public ushort FileName;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static extern SafeFileHandle CreateFileW(
        string path, uint access, uint share, IntPtr security, uint creation, uint flags, IntPtr template);

    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetFileInformationByHandle(
        SafeFileHandle file, int informationClass, [In] byte[] information, uint length);

    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandleEx(
        SafeFileHandle file, int informationClass, [Out] byte[] information, uint length);

    public static Civ6WindowsArtifactOutput CreateExclusive(string path)
    {
        const uint GenericRead = 0x80000000;
        const uint GenericWrite = 0x40000000;
        const uint DeleteAccess = 0x10000;
        const uint CreateNew = 1;
        const uint NormalAttributes = 0x80;
        var file = CreateFileW(path, GenericRead | GenericWrite | DeleteAccess, 0,
            IntPtr.Zero, CreateNew, NormalAttributes, IntPtr.Zero);
        if (file.IsInvalid)
        {
            int error = Marshal.GetLastWin32Error();
            file.Dispose();
            throw new Win32Exception(error, "Could not exclusively create Windows artifact staging file");
        }
        try
        {
            return new Civ6WindowsArtifactOutput(file);
        }
        catch
        {
            try { Discard(file); }
            finally { file.Dispose(); }
            throw;
        }
    }

    public void Publish(string destination)
    {
        Stream.Flush(flushToDisk: true);
        char[] name = destination.ToCharArray();
        int nameBytes = checked(name.Length * sizeof(char));
        int lengthOffset = Marshal.OffsetOf<RenameInfo>(nameof(RenameInfo.FileNameLength)).ToInt32();
        int nameOffset = Marshal.OffsetOf<RenameInfo>(nameof(RenameInfo.FileName)).ToInt32();
        // The zero header leaves ReplaceIfExists false and RootDirectory null.
        byte[] information = new byte[checked(nameOffset + nameBytes + sizeof(char))];
        Buffer.BlockCopy(BitConverter.GetBytes(nameBytes), 0, information, lengthOffset, sizeof(uint));
        Buffer.BlockCopy(name, 0, information, nameOffset, nameBytes);
        if (!SetFileInformationByHandle(handle, FileRenameInfo, information, (uint)information.Length))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not finalize the verified Windows ZIP");

        ConfirmIdentity(destination);
        published = true;
    }

    public void ConfirmIdentity(string path)
    {
        const uint ReadAttributes = 0x80;
        const uint ShareAll = 7;
        const uint OpenExisting = 3;
        const uint OpenReparsePoint = 0x00200000;
        using var observed = CreateFileW(path, ReadAttributes, ShareAll,
            IntPtr.Zero, OpenExisting, OpenReparsePoint, IntPtr.Zero);
        if (observed.IsInvalid)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not inspect the final Windows ZIP identity");

        if (!ReadIdentity(handle).AsSpan().SequenceEqual(ReadIdentity(observed)))
            throw new IOException("The final Windows ZIP path does not name the verified file");
    }

    private static byte[] ReadIdentity(SafeFileHandle file)
    {
        byte[] information = new byte[24]; // FILE_ID_INFO: volume serial number and 128-bit file ID.
        if (!GetFileInformationByHandleEx(file, FileIdInfo, information, (uint)information.Length))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not read Windows ZIP file identity");
        return information;
    }

    private static void Discard(SafeFileHandle file)
    {
        byte[] deleteOnClose = { 1 }; // FILE_DISPOSITION_INFO.DeleteFile.
        if (!SetFileInformationByHandle(file, FileDispositionInfo, deleteOnClose, (uint)deleteOnClose.Length))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Could not discard the unverified Windows ZIP");
    }

    public void Dispose()
    {
        if (handle.IsClosed)
            return;
        try
        {
            if (!published)
                Discard(handle);
        }
        finally
        {
            Stream.Dispose();
        }
    }
}
'@
}

$temporary = [IO.Path]::Combine($parent, [IO.Path]::GetRandomFileName())
$staging = $null
$received = [IO.File]::Open($inputZip, 'Open', 'Read', 'Read')
try {
    if ($received.Length -ne $size) {
        throw 'The received Windows ZIP size differs from the verified artifact'
    }
    $staging = [Civ6WindowsArtifactOutput]::CreateExclusive($temporary)
    $copy = $staging.Stream
    $received.CopyTo($copy)
    $copy.Position = 0
    $sha = (Get-FileHash -InputStream $copy -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($copy.Length -ne $size -or "sha256:$sha" -cne $receipt.server_digest) {
        throw 'Received ZIP bytes do not match the verified Windows artifact digest'
    }
    # Reconcile again after hashing. A new attempt can start while the ZIP is read.
    $current = Get-Civ6WindowsArtifact $api $request $artifactId $RunId $SourceSha $receipt.server_digest $size
    if ([DateTimeOffset]$current.created_at -ne $created -or [DateTimeOffset]$current.expires_at -ne $expires) {
        throw 'The Windows artifact changed during verification'
    }
    Confirm-SelectedRun $runUri
    if ($expires -le [DateTimeOffset]::UtcNow) {
        throw 'The Windows artifact expired during verification'
    }
    try {
        $staging.Publish($destination)
    } catch {
        $errorDetail = $_.Exception.GetBaseException()
        if ($errorDetail -is [ComponentModel.Win32Exception] -and $errorDetail.NativeErrorCode -in @(80, 183)) {
            throw 'The verified ZIP destination already exists'
        }
        throw
    }
} finally {
    try {
        if ($null -ne $staging) { $staging.Dispose() }
    } finally {
        $received.Dispose()
    }
}

[ordered]@{
    repository_id = [long]$repositoryId
    workflow_id = $workflowId
    run_id = $RunId
    run_attempt = $RunAttempt
    job_id = $job.id
    check_run_id = $receipt.check_run_id
    source_sha = $SourceSha
    artifact_id = $artifact.id
    server_digest = $artifact.digest
    size_in_bytes = $size
    zip_path = $destination
} | ConvertTo-Json -Compress
