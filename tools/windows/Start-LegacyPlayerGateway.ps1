# Drop-in supervisor for the existing Windows player entry scheduled task.
[CmdletBinding()]
param(
    [string]$ServerRoot,
    [ValidateRange(1, 65535)][int]$Port = 18447
)
$ErrorActionPreference = 'Stop'
if (-not $ServerRoot) {
    # PowerShell 5.1 with -File can bind defaults before it sets PSScriptRoot.
    $ServerRoot = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path))
}
$release = (Get-Content -Raw -LiteralPath (Join-Path $ServerRoot 'ops\current.json') | ConvertFrom-Json).sha256
if ($release -notmatch '^[a-f0-9]{64}$') { throw 'Invalid release pointer' }
$server = Join-Path $ServerRoot "releases\$release\OverField-Server"
$python = Join-Path $server 'runtime-win64\python.exe'
$entry = Join-Path $ServerRoot 'certs\player-entry'
$logs = Join-Path $ServerRoot 'state\player-entry'
$stdout = Join-Path $logs "gateway-$Port.stdout.log"
$stderr = Join-Path $logs "gateway-$Port.stderr.log"
$history = Join-Path $logs "gateway-$Port.supervisor.log"
$argsLine = '-B -u "{0}" --state "{1}" player-gateway --listen 127.0.0.1 --port {2} --cert "{3}" --key "{4}"' -f (
    (Join-Path $server 'of.py'), (Join-Path $ServerRoot 'state\realm'), $Port,
    (Join-Path $entry 'server.pem'), (Join-Path $entry 'server-key.pem')
)

# Windows PowerShell 5.1 can turn redirected native stderr into a terminating
# NativeCommandError. Keep both streams out of its error pipeline.
$delay = 1
while ($true) {
    $start = [datetime]::UtcNow
    $child = Start-Process -FilePath $python -ArgumentList $argsLine -WorkingDirectory $server -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    $exitStatus = $child.ExitCode
    $child.Dispose()
    $stop = [datetime]::UtcNow
    if (($stop - $start).TotalSeconds -ge 60) { $delay = 1 }
    Add-Content -LiteralPath $history -Value ("{0:o} started={1:o} exit={2} retry_seconds={3}" -f $stop, $start, $exitStatus, $delay)
    if (Test-Path -LiteralPath $stderr) { Copy-Item -LiteralPath $stderr -Destination ($stderr + '.previous') -Force }
    Start-Sleep -Seconds $delay
    $delay = [math]::Min(30, 2 * $delay)
}
