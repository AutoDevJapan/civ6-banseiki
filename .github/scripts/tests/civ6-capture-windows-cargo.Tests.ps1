param([string] $Emit, [string] $Directory, [int] $ParentProcess)

$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'The Windows Cargo capture tests require Windows' }

$finish = '{"reason":"build-finished","success":true}'
$artifact = '{"reason":"compiler-artifact","filenames":["非公開 file"],"profile":{"opt_level":"s"}}'
$encoding = [Text.UTF8Encoding]::new($false)

# Run this file as a native child, with no build, network or product binaries.
if ($Emit) {
    if ($Emit -eq 'hold') {
        # Announce the lock only after the command which spawned us is gone.
        try { $parent = [Diagnostics.Process]::GetProcessById($ParentProcess) }
        catch [ArgumentException] { $parent = $null }
        if ($parent) {
            try { if (!$parent.WaitForExit(5000)) { exit 92 } }
            finally { $parent.Dispose() }
        }
        $handle = [IO.File]::Open((Join-Path $Directory 'active'), 'CreateNew', 'Write', 'None')
        try {
            [Console]::OpenStandardOutput().Write($encoding.GetBytes("$artifact`n$finish`n"))
            [Console]::Error.Write('held by descendant')
            Start-Sleep -Seconds 18
        } finally {
            $handle.Dispose()
        }
        exit 0
    }
    if ($args.Count -ne 1 -or $args[0] -cne '--message-format=json-render-diagnostics') { exit 90 }
    $out = [Console]::OpenStandardOutput()
    $err = [Console]::OpenStandardError()
    $err.Write($encoding.GetBytes("private-stderr`r`n"))
    switch ($Emit) {
        'mixed' {
            $err.Write([byte[]]::new(128KB))
            $out.Write($encoding.GetBytes((' ' * 96KB) + $artifact + "`r`n"))
            $err.Write([byte[]]@(255, 0, 128))
            $out.Write($encoding.GetBytes($finish))
            $err.Write($encoding.GetBytes('after-finish'))
        }
        'exact' {
            $err.Write([byte[]]::new(16MB - $encoding.GetByteCount("private-stderr`r`n")))
            $out.Write($encoding.GetBytes((' ' * (16MB - $finish.Length)) + $finish))
        }
        'stdout-limit' { $out.Write($encoding.GetBytes($finish + (' ' * (16MB + 1 - $finish.Length)))) }
        'stderr-limit' {
            $out.Write($encoding.GetBytes("$finish`n"))
            $err.Write([byte[]]::new(16MB + 1 - $encoding.GetByteCount("private-stderr`r`n")))
        }
        { $_ -in 'pipe-cancel', 'pipe-timeout' } {
            $child = [Diagnostics.ProcessStartInfo]::new("$PSHOME/pwsh.exe")
            $child.UseShellExecute = $false
            $child.CreateNoWindow = $true
            $child.RedirectStandardInput = $true
            foreach ($arg in @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath,
                    '-Emit', 'hold', '-Directory', $Directory, '-ParentProcess', $PID)) {
                $child.ArgumentList.Add([string] $arg)
            }
            $holder = [Diagnostics.Process]::Start($child)
            $holder.StandardInput.Close()
            $holder.Dispose()
        }
        'cancel' {
            $handle = [IO.File]::Open((Join-Path $Directory 'active'), 'CreateNew', 'Write', 'None')
            try {
                $out.Write($encoding.GetBytes("$artifact`n"))
                Start-Sleep -Seconds 15
            } finally {
                $handle.Dispose()
            }
        }
        'bad-utf8' { $out.Write([byte[]]@(255, 10)); $out.Write($encoding.GetBytes($finish)) }
        'malformed' { $out.Write($encoding.GetBytes('{"private-stdout":')) }
        'missing' { $out.Write($encoding.GetBytes($artifact)) }
        'multi-cancel' { $out.Write($encoding.GetBytes("$artifact`n$artifact`n$finish`n")) }
        'digest-cancel' { $out.Write($encoding.GetBytes($finish)) }
        'conflict' { $out.Write($encoding.GetBytes('{"reason":"build-finished","success":false,"success":true}')) }
        'reverse' { $out.Write($encoding.GetBytes('{"reason":"build-finished","success":true,"success":false}')) }
        'reason' { $out.Write($encoding.GetBytes('{"reason":"other","reas\u006fn":"build-finished","success":true}')) }
        'comma' { $out.Write($encoding.GetBytes('{"reason":"build-finished","success":true,}')) }
        'quote' { $out.Write($encoding.GetBytes("{'reason':'build-finished','success':true}")) }
        'embedded-nul' { $out.Write($encoding.GetBytes('{"reason":"build-\u0000finished","success":true}')) }
        'failed' {
            $err.Write($encoding.GetBytes(('x' * 1543)))
            $out.Write($encoding.GetBytes('{"reason":"build-finished","success":false}' + [char]10))
            $err.Write([byte[]]::new(128KB + 1))
            exit 101
        }
        'string' { $out.Write($encoding.GetBytes('{"reason":"build-finished","success":"true"}')) }
        'duplicate' { $out.Write($encoding.GetBytes("$finish`n$finish")) }
        'trailing' { $out.Write($encoding.GetBytes("$finish`nprivate-stdout")) }
        'exit' { $out.Write($encoding.GetBytes("$finish`n")); exit 17 }
        default { exit 91 }
    }
    exit 0
}

$scriptPath = Join-Path $PSScriptRoot '../civ6-capture-windows-cargo.ps1'
$pwsh = (Get-Command pwsh.exe).Source
$root = [IO.Directory]::CreateTempSubdirectory('cargo capture ').FullName
$passed = [Collections.Generic.List[string]]::new()

function Test-Capture([string] $Case, [string] $Failure) {
    $dir = [IO.Directory]::CreateDirectory((Join-Path $root $Case)).FullName
    $cancel = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds(30))
    $received = [Collections.Generic.List[string]]::new()
    $capture = @{
        CargoCommand = $pwsh
        CargoArguments = @('-NoProfile', '-NonInteractive', '-File', $PSCommandPath, '-Emit', $Case, '-Directory', $dir)
        CargoOutput = Join-Path $dir 'stdout'
        CargoErrors = Join-Path $dir 'stderr'
        CancellationToken = $cancel.Token
        OnArtifact = {
            param($record, $message)
            if ($record.profile.opt_level -cne 's') { throw 'Wrong profile' }
            $received.Add($message)
            if ($Case -in 'cancel', 'multi-cancel') { $cancel.Cancel() }
            if ($Case -eq 'pipe-cancel') { $cancel.CancelAfter(650) }
        }
    }
    if ($Case -eq 'existing') { [IO.File]::WriteAllText($capture.CargoErrors, 'held') }
    $breakpoint = $null
    if ($Case -eq 'digest-cancel') {
        # Cancel after hashing, without depending on scheduler timing.
        $boundary = Select-String -LiteralPath $scriptPath -SimpleMatch '$job.Dispose()'
        $breakpoint = Set-PSBreakpoint -Script $scriptPath -Line $boundary.LineNumber -Action { $cancel.Cancel() }
    }
    $problem = $null
    $output = [Collections.Generic.List[object]]::new()
    try {
        & $scriptPath @capture | ForEach-Object { $output.Add($_) }
    } catch {
        $problem = $_.Exception.Message
    } finally {
        if ($breakpoint) { Remove-PSBreakpoint -Breakpoint $breakpoint }
        $wasCancelled = $cancel.IsCancellationRequested
        $cancel.Dispose()
    }
    if ($Failure) {
        if ($output.Count -or $problem -cne $Failure) { throw "Unexpected failure result for $Case" }
    } elseif ($problem -or $output.Count -ne 1 -or
        $output[0] -cne (Get-FileHash -LiteralPath $capture.CargoOutput -Algorithm SHA256).Hash.ToLowerInvariant()) {
        throw "Unexpected success result for $Case"
    }
    $stdout = [IO.File]::ReadAllBytes($capture.CargoOutput)
    $stderr = [IO.File]::ReadAllBytes($capture.CargoErrors)
    if ($stdout.Length -gt 16MB -or $stderr.Length -gt 16MB) { throw "Evidence overflow for $Case" }
    switch ($Case) {
        'mixed' {
            $raw = $encoding.GetBytes((' ' * 96KB) + $artifact + "`r`n" + $finish)
            $errors = $encoding.GetBytes("private-stderr`r`n") + [byte[]]::new(128KB) +
                [byte[]]@(255, 0, 128) + $encoding.GetBytes('after-finish')
            if (![Linq.Enumerable]::SequenceEqual[byte]($stdout, $raw) -or
                ![Linq.Enumerable]::SequenceEqual[byte]($stderr, [byte[]] $errors) -or
                $received.Count -ne 1 -or $received[0] -cne $artifact) {
                throw 'Raw bytes or the artifact record changed'
            }
        }
        'exact' {
            if ($stdout.Length -ne 16MB -or $stderr.Length -ne 16MB) { throw 'Truncated evidence at limit' }
        }
        'stdout-limit' {
            if ($stdout.Length -ne 16MB) { throw 'Missing stdout prefix' }
        }
        'stderr-limit' {
            if ($stderr.Length -ne 16MB) { throw 'Missing stderr prefix' }
        }
        'failed' {
            $errors = $encoding.GetBytes("private-stderr`r`n" + ('x' * 1543)) + [byte[]]::new(128KB + 1)
            if (![Linq.Enumerable]::SequenceEqual[byte]($stderr, [byte[]]$errors)) {
                throw 'Lost diagnostics around the unsuccessful build record'
            }
        }
        'multi-cancel' {
            if ($received.Count -ne 1) { throw 'Notified another artifact after cancellation' }
        }
        'digest-cancel' {
            if (!$wasCancelled) { throw 'Did not reach the cancellation boundary' }
        }
        'exit' {
            if (!$stdout.Length -or !$stderr.Length) { throw 'Missing failure diagnostics' }
        }
        'existing' {
            if ($encoding.GetString($stderr) -cne 'held') { throw 'Replaced existing evidence' }
        }
        { $_ -in 'cancel', 'pipe-cancel', 'pipe-timeout' } {
            if ($received.Count -ne 1) { throw 'Did not observe the live artifact' }
            [IO.File]::Open((Join-Path $dir 'active'), 'Open', 'Read', 'None').Dispose()
        }
    }
    $passed.Add($Case)
}

try {
    Test-Capture 'conflict' 'Invalid Cargo JSON message'
    Test-Capture 'reverse' 'Invalid Cargo JSON message'
    Test-Capture 'reason' 'Invalid Cargo JSON message'
    Test-Capture 'comma' 'Invalid Cargo JSON message'
    Test-Capture 'quote' 'Invalid Cargo JSON message'
    Test-Capture 'embedded-nul' 'Cargo build completion is missing'
    Test-Capture 'multi-cancel' 'Windows Cargo capture cancelled'
    Test-Capture 'digest-cancel' 'Windows Cargo capture cancelled'
    Test-Capture 'mixed'
    Test-Capture 'exact'
    Test-Capture 'stdout-limit' 'Windows Cargo stdout exceeds the evidence limit'
    Test-Capture 'stderr-limit' 'Windows Cargo stderr exceeds the evidence limit'
    Test-Capture 'bad-utf8' 'Invalid Cargo UTF-8 output'
    Test-Capture 'malformed' 'Invalid Cargo JSON message'
    Test-Capture 'missing' 'Cargo build completion is missing'
    Test-Capture 'failed' 'Cargo reported an unsuccessful build'
    Test-Capture 'string' 'Cargo reported an unsuccessful build'
    Test-Capture 'duplicate' 'Unexpected data after Cargo build completion'
    Test-Capture 'trailing' 'Unexpected data after Cargo build completion'
    Test-Capture 'exit' 'Windows Cargo build failed (exit 17)'
    Test-Capture 'existing' 'Could not create Windows Cargo evidence files'
    Test-Capture 'cancel' 'Windows Cargo capture cancelled'
    Test-Capture 'pipe-cancel' 'Windows Cargo capture cancelled'
    Test-Capture 'pipe-timeout' 'Windows Cargo pipes did not close'
} finally {
    $scratch = Get-Item -LiteralPath $root
    if ($scratch.Parent.FullName -ne [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetTempPath()) -or
        !$scratch.Name.StartsWith('cargo capture ') -or $scratch.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)) {
        throw 'Unexpected Cargo test directory'
    }
    [IO.Directory]::Delete($scratch.FullName, $true)
}
@{ passed = $passed.Count; cases = $passed.ToArray() } | ConvertTo-Json -Compress
