param([string] $Emit, [string] $Directory)

$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'The Windows Cargo capture tests require Windows' }

$finish = '{"reason":"build-finished","success":true}'
$artifact = '{"reason":"compiler-artifact","filenames":["非公開 file"],"profile":{"opt_level":"s"}}'
$encoding = [Text.UTF8Encoding]::new($false)

# Run this file as a native child, with no build, network or product binaries.
if ($Emit) {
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
        'failed' { $out.Write($encoding.GetBytes('{"reason":"build-finished","success":false}')) }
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
            if ($Case -eq 'cancel') { $cancel.Cancel() }
        }
    }
    if ($Case -eq 'existing') { [IO.File]::WriteAllText($capture.CargoErrors, 'held') }
    $problem = $null
    $output = [Collections.Generic.List[object]]::new()
    try {
        & $scriptPath @capture | ForEach-Object { $output.Add($_) }
    } catch {
        $problem = $_.Exception.Message
    } finally {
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
        'exit' {
            if (!$stdout.Length -or !$stderr.Length) { throw 'Missing failure diagnostics' }
        }
        'existing' {
            if ($encoding.GetString($stderr) -cne 'held') { throw 'Replaced existing evidence' }
        }
        'cancel' {
            if ($received.Count -ne 1) { throw 'Cancellation did not follow the live artifact' }
            [IO.File]::Open((Join-Path $dir 'active'), 'Open', 'Read', 'None').Dispose()
        }
    }
    $passed.Add($Case)
}

try {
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
    @{ passed = $passed.Count; cases = $passed.ToArray() } | ConvertTo-Json -Compress
} finally {
    if ([IO.Path]::GetDirectoryName($root) -ne [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetTempPath())) {
        throw 'Unexpected Cargo test directory'
    }
    [IO.Directory]::Delete($root, $true)
}
