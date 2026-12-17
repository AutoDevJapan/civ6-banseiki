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

function Read-CargoRecord {
    try {
        $message = $utf8.GetString($line.GetBuffer(), 0, [int]$line.Length).Trim()
    } catch {
        throw 'Invalid Cargo UTF-8 output'
    }
    $line.SetLength(0)
    if (!$message) { return }
    if ($script:finished) { throw 'Unexpected data after Cargo build completion' }
    if (!$message.StartsWith('{')) { return }
    try {
        $record = ConvertFrom-Json -InputObject $message -AsHashtable
    } catch {
        throw 'Invalid Cargo JSON message'
    }
    if ($record.reason -isnot [string]) { throw 'Invalid Cargo JSON message' }
    if ($record.reason -ceq 'build-finished') {
        if ($record.success -isnot [bool] -or !$record.success) {
            throw 'Cargo reported an unsuccessful build'
        }
        $script:finished = $true
    } elseif ($OnArtifact -and $record.reason -ceq 'compiler-artifact') {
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

$process = [Diagnostics.Process]::new()
$start = $process.StartInfo
$start.FileName = (Get-Command -Name $CargoCommand -CommandType Application | Select-Object -First 1).Source
$start.WorkingDirectory = $PWD.ProviderPath
$start.CreateNoWindow = $true
$start.UseShellExecute = $false
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
foreach ($argument in $CargoArguments) { $start.ArgumentList.Add($argument) }
$start.ArgumentList.Add('--message-format=json-render-diagnostics')

$stdout = $stderr = $null
$started = $false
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
    if ($process.ExitCode -ne 0) { throw "Windows Cargo build failed (exit $($process.ExitCode))" }
    if (!$finished) { throw 'Cargo build completion is missing' }
    $stderr.Flush()
    $stdout.Position = 0
    $digest = [Security.Cryptography.SHA256]::HashData($stdout)
} finally {
    try {
        # On abort, reap only the command launched by this capture.
        if ($started -and !$process.HasExited) {
            $process.Kill($true)
            if (!$process.WaitForExit(5000)) { throw 'Windows Cargo cancellation did not complete' }
        }
    } finally {
        $process.Dispose()
        $line.Dispose()
        if ($stdout) { $stdout.Dispose() }
        if ($stderr) { $stderr.Dispose() }
    }
}
[Convert]::ToHexString($digest).ToLowerInvariant()
