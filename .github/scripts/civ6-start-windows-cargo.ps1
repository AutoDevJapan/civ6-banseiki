# The caller assigns this launcher to its private job before releasing the
# start gate. No Cargo process can create a child outside that job at startup.
$ErrorActionPreference = 'Stop'
if ([Console]::OpenStandardInput().ReadByte() -ne 1) { exit 125 }

$start = [Diagnostics.ProcessStartInfo]::new($args[0])
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardInput = $true
# Leave stdout and stderr attached to the caller's original byte streams.
for ($i = 1; $i -lt $args.Count; $i++) { $start.ArgumentList.Add($args[$i]) }
$command = [Diagnostics.Process]::Start($start)
try {
    $command.StandardInput.Close()
    $command.WaitForExit()
    $status = $command.ExitCode
} finally {
    $command.Dispose()
}
exit $status
