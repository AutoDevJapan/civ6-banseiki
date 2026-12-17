[CmdletBinding()]
param(
    [Parameter(Mandatory)][string[]] $CargoArguments,
    [Parameter(Mandatory)][string] $CargoOutput,
    [Parameter(Mandatory)][string] $CargoErrors,
    [string] $CargoCommand = 'cargo',
    [scriptblock] $OnArtifact,
    [Threading.CancellationToken] $CancellationToken = [Threading.CancellationToken]::None
)

$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$line = [IO.MemoryStream]::new()
$finished = $false
$succeeded = $false

function Read-CargoRecord {
    try {
        $message = $utf8.GetString($line.GetBuffer(), 0, [int]$line.Length).Trim()
    } catch {
        throw 'Invalid Cargo UTF-8 output'
    }
    $line.SetLength(0)
    if (!$message) { return }
    if ($CancellationToken.IsCancellationRequested) { throw 'Windows Cargo capture cancelled' }
    if ($script:finished) { throw 'Unexpected data after Cargo build completion' }
    if (!$message.StartsWith('{')) { return }
    # Inspect the original keys before converting a record to a hashtable,
    # which would silently keep only the last of two conflicting values.
    $doc = $null
    try {
        $doc = [Text.Json.JsonDocument]::Parse($message, [Text.Json.JsonDocumentOptions]::new())
        $keys = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
        foreach ($field in $doc.RootElement.EnumerateObject()) {
            if (!$keys.Add($field.Name)) { throw 'Duplicate Cargo field' }
        }
        $reason = $doc.RootElement.GetProperty('reason').GetString()
        if ($reason.Equals('build-finished', [StringComparison]::Ordinal)) {
            # Cargo can still emit diagnostics after reporting a failed build.
            $script:finished = $true
            $script:succeeded = $doc.RootElement.GetProperty('success').ValueKind -eq [Text.Json.JsonValueKind]::True
        } elseif ($OnArtifact -and $reason.Equals('compiler-artifact', [StringComparison]::Ordinal)) {
            $record = ConvertFrom-Json -InputObject $message -AsHashtable
        } else {
            return
        }
    } catch {
        throw 'Invalid Cargo JSON message'
    } finally {
        if ($doc) { $doc.Dispose() }
    }
    if (!$script:finished) {
        if ($CancellationToken.IsCancellationRequested) { throw 'Windows Cargo capture cancelled' }
        $null = & $OnArtifact $record $message
    }
}

# Split only the parser's input. Keep the exact pipe bytes, including CRLF and
# any final record without a newline, for the digest checked by the verifier.
function Read-CargoChunk([byte[]] $Bytes, [int] $Count) {
    $offset = 0
    while ($offset -lt $Count) {
        $end = [Array]::IndexOf($Bytes, [byte]10, $offset, ($Count - $offset))
        if ($end -lt 0) {
            $line.Write($Bytes, $offset, ($Count - $offset))
            return
        }
        $line.Write($Bytes, $offset, ($end - $offset))
        Read-CargoRecord
        $offset = $end + 1
    }
    if ($Count -eq 0 -and $line.Length) { Read-CargoRecord }
}

# Process.Kill(true) cannot reach descendants once their parent exits.
# Keep a non-inheritable handle to the build job until both pipes close.
if (!('WindowsCargoJob' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public sealed class WindowsCargoJob : IDisposable
{
    [StructLayout(LayoutKind.Sequential)]
    private struct ExtendedLimits {
        public long ProcessTime, JobTime;
        public uint Flags;
        public UIntPtr MinimumWorkingSet, MaximumWorkingSet;
        public uint ProcessLimit;
        public UIntPtr Affinity;
        public uint Priority, Scheduling;
        public ulong Reads, Writes, Others, BytesRead, BytesWritten, OtherBytes;
        public UIntPtr ProcessMemory, JobMemory, PeakProcessMemory, PeakJobMemory;
    }

    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern SafeFileHandle CreateJobObjectW(IntPtr attributes, IntPtr name);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(SafeFileHandle job, int kind, ref ExtendedLimits limits, int size);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(SafeFileHandle job, SafeProcessHandle process);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool TerminateJobObject(SafeFileHandle job, uint code);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool QueryInformationJobObject(SafeFileHandle job, int kind, [Out] byte[] data, int size, IntPtr returned);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern SafeProcessHandle OpenProcess(uint access, bool inherit, uint id);
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern uint WaitForSingleObject(SafeProcessHandle process, uint milliseconds);

    private readonly SafeFileHandle job = CreateJobObjectW(IntPtr.Zero, IntPtr.Zero);

    public WindowsCargoJob()
    {
        if (job.IsInvalid) throw new Win32Exception();
        const int JobObjectExtendedLimitInformation = 9;
        const uint KillOnJobClose = 0x2000;
        var limits = new ExtendedLimits { Flags = KillOnJobClose };
        if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, ref limits, Marshal.SizeOf<ExtendedLimits>())) {
            var error = new Win32Exception();
            job.Dispose();
            throw error;
        }
    }

    public void Attach(SafeProcessHandle process)
    {
        if (!AssignProcessToJobObject(job, process)) throw new Win32Exception();
    }

    // A job can report zero active members before their handles have closed.
    // Pin wait-only handles before terminating the job. Never terminate by PID.
    private void CollectWaitHandles(List<SafeProcessHandle> members)
    {
        const int JobObjectBasicProcessIdList = 3, MoreData = 234;
        const uint Synchronize = 0x00100000;
        for (int capacity = 32; capacity <= 65536; capacity *= 2) {
            var data = new byte[8 + capacity * IntPtr.Size];
            if (!QueryInformationJobObject(job, JobObjectBasicProcessIdList, data, data.Length, IntPtr.Zero)) {
                if (Marshal.GetLastWin32Error() == MoreData) continue;
                throw new Win32Exception();
            }
            int count = BitConverter.ToInt32(data, 4);
            if (count < BitConverter.ToInt32(data, 0)) continue;
            for (int i = 0; i < count; i++) {
                uint id = BitConverter.ToUInt32(data, 8 + i * IntPtr.Size);
                var handle = OpenProcess(Synchronize, false, id);
                if (!handle.IsInvalid) members.Add(handle);
                else if (Marshal.GetLastWin32Error() != 87) throw new Win32Exception();
                // ERROR_INVALID_PARAMETER means the process has already gone.
            }
            return;
        }
        throw new InvalidOperationException("Could not enumerate the Windows Cargo job");
    }

    public void Dispose()
    {
        var members = new List<SafeProcessHandle>();
        try {
            CollectWaitHandles(members);
            if (!TerminateJobObject(job, 1)) throw new Win32Exception();
            var timer = Stopwatch.StartNew();
            foreach (var member in members) {
                uint remaining = (uint)Math.Max(0, 5000 - timer.ElapsedMilliseconds);
                if (WaitForSingleObject(member, remaining) != 0)
                    throw new TimeoutException("Windows Cargo job did not stop");
            }
        } finally {
            foreach (var member in members) member.Dispose();
            job.Dispose();
        }
    }
}
'@
}

$process = [Diagnostics.Process]::new()
$start = $process.StartInfo
$start.FileName = Join-Path $PSHOME 'pwsh.exe'
$start.RedirectStandardInput = $true
$command = (Get-Command -Name $CargoCommand -CommandType Application | Select-Object -First 1).Source
foreach ($arg in @('-NoProfile', '-NonInteractive', '-File', "$PSScriptRoot/civ6-start-windows-cargo.ps1", $command)) {
    $start.ArgumentList.Add($arg)
}
$start.WorkingDirectory = $PWD.ProviderPath
$start.CreateNoWindow = $true
$start.UseShellExecute = $false
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
foreach ($argument in $CargoArguments) { $start.ArgumentList.Add($argument) }
$start.ArgumentList.Add('--message-format=json-render-diagnostics')

$stdout = $stderr = $null
$job = [WindowsCargoJob]::new()
$started = $attached = $false
$clock = [Diagnostics.Stopwatch]::StartNew()
try {
    if ($CancellationToken.IsCancellationRequested) { throw 'Windows Cargo capture cancelled' }
    try {
        $stdout = [IO.File]::Open($CargoOutput, 'CreateNew', 'ReadWrite', 'Read')
        $stderr = [IO.File]::Open($CargoErrors, 'CreateNew', 'Write', 'Read')
    } catch {
        throw 'Could not create Windows Cargo evidence files'
    }
    $started = $process.Start()
    if (!$started) { throw 'Could not start Windows Cargo build' }
    $job.Attach($process.SafeHandle)
    $attached = $true
    $process.StandardInput.BaseStream.WriteByte(1)
    $process.StandardInput.Close()
    $exit = $process.WaitForExitAsync()
    $pipes = @(
        @{ Name = 'stdout'; Input = $process.StandardOutput.BaseStream; File = $stdout }
        @{ Name = 'stderr'; Input = $process.StandardError.BaseStream; File = $stderr }
    )
    foreach ($pipe in $pipes) {
        $pipe.Buffer = [byte[]]::new(32KB)
        $pipe.Read = $pipe.Input.ReadAsync($pipe.Buffer, 0, $pipe.Buffer.Length)
    }
    # Always have a read pending on each open stream. Exit is not EOF, and EOF
    # alone does not prove that the command exited successfully.
    $drain = $null
    while ($true) {
        if ($CancellationToken.IsCancellationRequested) { throw 'Windows Cargo capture cancelled' }
        if ($clock.Elapsed.TotalHours -ge 6) { throw 'Windows Cargo capture timed out' }
        if ($exit.IsCompleted -and !$drain) {
            [void]$exit.GetAwaiter().GetResult()
            $drain = [Diagnostics.Stopwatch]::StartNew()
        }
        $pending = @($pipes.Read.Where({ $null -ne $_ }))
        if (!$drain) { $pending += $exit }
        if (!$pending.Count) { break }
        if ($drain -and $drain.Elapsed.TotalSeconds -ge 10) { throw 'Windows Cargo pipes did not close' }
        [void][Threading.Tasks.Task]::WaitAny([Threading.Tasks.Task[]] $pending, 200)
        foreach ($pipe in $pipes) {
            if (!$pipe.Read.IsCompleted) { continue }
            $n = $pipe.Read.GetAwaiter().GetResult()
            $remaining = 16MB - $pipe.File.Position
            if ($n -gt $remaining) {
                $pipe.File.Write($pipe.Buffer, 0, $remaining)
                throw "Windows Cargo $($pipe.Name) exceeds the evidence limit"
            }
            $pipe.File.Write($pipe.Buffer, 0, $n)
            if ($pipe.Name -eq 'stdout') { Read-CargoChunk $pipe.Buffer $n }
            $pipe.Read = $null
            if ($n) { $pipe.Read = $pipe.Input.ReadAsync($pipe.Buffer, 0, $pipe.Buffer.Length) }
        }
    }
    if ($finished -and !$succeeded) { throw 'Cargo reported an unsuccessful build' }
    if ($process.ExitCode -ne 0) { throw "Windows Cargo build failed (exit $($process.ExitCode))" }
    if (!$finished) { throw 'Cargo build completion is missing' }
    $stderr.Flush()
    $stdout.Position = 0
    $digest = [Security.Cryptography.SHA256]::HashData($stdout)
} finally {
    try {
        $job.Dispose()
        if ($started -and !$attached) {
            # An unassigned launcher is still waiting for the start byte.
            $process.StandardInput.Close()
            if (!$process.WaitForExit(5000)) { $process.Kill() }
        }
    } finally {
        $process.Dispose()
        $line.Dispose()
        if ($stdout) { $stdout.Dispose() }
        if ($stderr) { $stderr.Dispose() }
    }
}
if ($CancellationToken.IsCancellationRequested) { throw 'Windows Cargo capture cancelled' }
[Convert]::ToHexString($digest).ToLowerInvariant()
