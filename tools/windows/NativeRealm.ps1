# Windows PowerShell 5.1. The scheduled task owns the foreground game process.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ServerRoot,
    [Parameter(Mandatory)][ValidateSet('Run','Status','Start','Stop','Restart','Backup','Deploy','Manager','CheckStopped','HoldIngress','OpenIngress')][string]$Action,
    [switch]$NoRestart,[string]$ZipPath,[string]$ReleaseName
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Off
$root = (Resolve-Path -LiteralPath $ServerRoot).Path
$ops = Join-Path $root 'ops'
$cfg = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $ops 'native-realm.json') | ConvertFrom-Json
function Resolve-Setting([string]$name) {
    $value = [string]$cfg.$name
    if (!$value) { throw "Missing setting: $name" }
    if ([IO.Path]::IsPathRooted($value)) { return [IO.Path]::GetFullPath($value) }
    return [IO.Path]::GetFullPath((Join-Path $root $value))
}
$binary = Resolve-Setting 'binary'
$httpPort = [int]$cfg.http_port
$gamePort = [int]$cfg.game_port
$adminPort = [int]$cfg.admin_port
$task = [string]$cfg.realm_task
$gateways = @($cfg.gateway_tasks | Where-Object { $_ })
$ingressState = Join-Path $ops 'native-gateway-hold.json'
$timeout = [int]$cfg.timeout_seconds
if ($timeout -le 0 -or !$task -or $task -in $gateways) { throw 'Invalid realm task or timeout' }
if ((@($httpPort,$gamePort,$adminPort | Sort-Object -Unique).Count -ne 3) -or
    (@($httpPort,$gamePort,$adminPort | Where-Object { $_ -lt 1 -or $_ -gt 65535 }).Count -gt 0)) { throw 'Invalid realm listener ports' }
$adminUrl = "http://127.0.0.1:$adminPort/admin"
$savedEnvironment=@{}
function Set-ServiceVariable([string]$name,[string]$value) {
    if (!$savedEnvironment.ContainsKey($name)) { $savedEnvironment[$name]=[Environment]::GetEnvironmentVariable($name,'Process') }
    [Environment]::SetEnvironmentVariable($name,$value,'Process')
}

function Load-ServiceEnvironment {
    if ($cfg.environment_file) {
        $vars = Get-Content -Raw -Encoding UTF8 -LiteralPath (Resolve-Setting 'environment_file') | ConvertFrom-Json
        foreach ($v in $vars.PSObject.Properties) {
            if ($v.Name -notmatch '^(?:OFSF_|OF_)[A-Z0-9_]+$' -or $v.Value -isnot [string]) { throw 'Unexpected service environment entry' }
            Set-ServiceVariable $v.Name $v.Value
        }
    }
    Set-ServiceVariable 'OF_ADMIN_PORT' ([string]$adminPort)
    if (!$env:OF_ADMIN_TOKEN -or !$env:OFSF_DATABASE_URL) { throw 'Missing the management token or PostgreSQL connection' }
}
function Listener-Table {
    # Avoid WMI inventory of established game connections on every health check.
    if (!('OfsfListenerTable' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Net;
using System.Runtime.InteropServices;
public sealed class OfsfListenerTable {
    public int LocalPort { get; private set; }
    public int OwningProcess { get; private set; }
    [DllImport("iphlpapi.dll")]
    static extern uint GetExtendedTcpTable(IntPtr buffer, ref int bytes, bool sorted, int family, int table, uint reserved);
    public static List<OfsfListenerTable> Read() {
        var listeners = new List<OfsfListenerTable>();
        foreach (int family in new int[]{2,23}) {
            int bytes = 0;
            uint code = GetExtendedTcpTable(IntPtr.Zero, ref bytes, false, family, 3, 0);
            if (family == 23 && (code == 50 || code == 232)) continue;
            while (code == 122) {
                IntPtr buffer = Marshal.AllocHGlobal(bytes);
                try {
                    code = GetExtendedTcpTable(buffer, ref bytes, false, family, 3, 0);
                    if (code != 0) continue;
                    int rows = Marshal.ReadInt32(buffer);
                    int stride = family == 2 ? 24 : 56;
                    for (int i=0; i<rows; ++i) {
                        IntPtr row = IntPtr.Add(buffer, 4+i*stride);
                        short port = (short)Marshal.ReadInt32(row, family == 2 ? 8 : 20);
                        listeners.Add(new OfsfListenerTable {
                            LocalPort = (ushort)IPAddress.NetworkToHostOrder(port),
                            OwningProcess = Marshal.ReadInt32(row, stride-4)
                        });
                    }
                } finally { Marshal.FreeHGlobal(buffer); }
            }
            if (code != 0) throw new Win32Exception((int)code);
        }
        return listeners;
    }
}
'@
    }
    [OfsfListenerTable]::Read()
}
function Realm-Listeners {
    @(Listener-Table | Where-Object { $_.LocalPort -in @($gamePort,$httpPort,$adminPort) })
}
function Realm-State {
    $owners = @(Realm-Listeners)
    $owned = $owners | Group-Object OwningProcess
    $healthy = $false
    $nativeProcess = $false
    if (@($owned).Count -eq 1) {
        $image = (Get-Process -Id ([int]$owned.Name) -ErrorAction SilentlyContinue).Path
        $nativeProcess = $image -and ([IO.Path]::GetFullPath($image) -ieq $binary)
        if ($nativeProcess -and @($owners.LocalPort | Sort-Object -Unique).Count -eq 3) {
            try {
                $reply = Invoke-RestMethod "http://127.0.0.1:$httpPort/healthz" -TimeoutSec 3
                $healthy = $reply.engine -ceq 'rust' -and $reply.status -eq 'ok'
            } catch { $healthy = $false }
        }
    }
    $engine=if ($healthy) {'rust'} elseif ($owners.Count) {'unverified'} else {'stopped'}
    [pscustomobject]@{engine=$engine; release_sha256=$cfg.release_sha256; release_name=$cfg.release_name; task=[string](Get-ScheduledTask -TaskName $task).State; ingress_held=(Test-Path -LiteralPath $ingressState);
        healthy=[bool]$healthy; native_process=[bool]$nativeProcess; listening=@($owners|ForEach-Object LocalPort|Sort-Object -Unique)}
}
function Wait-Realm([bool]$running) {
    $waitSeconds = if ($running) { $timeout } else { 120 + $timeout }
    $until = [DateTime]::UtcNow.AddSeconds($waitSeconds)
    do {
        $s = Realm-State
        if ($running -and $s.healthy) { return }
        if (!$running -and !$s.listening.Count -and $s.task -notin @('Running','Queued')) { return }
        Start-Sleep -Milliseconds 400
    } while ([DateTime]::UtcNow -lt $until)
    throw 'Realm did not reach the requested state'
}
function Start-Realm {
    $s = Realm-State
    if (!$s.healthy) {
        if ($s.listening.Count -and !$s.native_process) { throw 'Realm ports belong to a different process' }
        if ($s.task -notin @('Running','Queued')) { Start-ScheduledTask -TaskName $task }
        Wait-Realm $true
    }
    if (!(Test-Path -LiteralPath $ingressState)) {
        foreach ($gateway in $gateways) {
            if ((Get-ScheduledTask -TaskName $gateway).State -notin @('Running','Queued','Disabled')) { Start-ScheduledTask -TaskName $gateway }
        }
    }
}
function Closed-Ingress {
    $listeners = @(Listener-Table | Where-Object { $_.LocalPort -in @($cfg.gateway_ports) })
    return ($listeners.Count -eq 0)
}
function Hold-Ingress {
    if (!(Test-Path -LiteralPath $ingressState)) {
        $enabled = @($gateways | Where-Object { (Get-ScheduledTask -TaskName $_).State -ne 'Disabled' })
        $tmp = $ingressState + '.' + [guid]::NewGuid().ToString('N')
        [IO.File]::WriteAllText($tmp,(@{enabled=$enabled}|ConvertTo-Json -Compress))
        [IO.File]::Move($tmp,$ingressState)
    }
    foreach ($gateway in $gateways) {
        $s = (Get-ScheduledTask -TaskName $gateway).State
        if ($s -ne 'Disabled') { Disable-ScheduledTask -TaskName $gateway | Out-Null }
        if ($s -in @('Running','Queued')) { Stop-ScheduledTask -TaskName $gateway }
    }
    $until=[DateTime]::UtcNow.AddSeconds($timeout)
    while (!(Closed-Ingress)) {
        if ([DateTime]::UtcNow -ge $until) { throw 'An ingress listener is still owned by a running process; inspect it before switching' }
        Start-Sleep -Milliseconds 400
    }
}
function Open-Ingress {
    if (!(Test-Path -LiteralPath $ingressState)) { return }
    if (Test-Path -LiteralPath (Join-Path $ops 'native-authority.enabled')) {
        if (!(Realm-State).healthy) { throw 'Native authority must pass its health check before opening ingress' }
    } else {
        $reply=Invoke-RestMethod "http://127.0.0.1:$httpPort/healthz" -TimeoutSec 3
        if (!$reply.ok -or $reply.service -cne 'overfield-local-v1' -or $reply.engine -ceq 'rust') { throw 'Legacy authority must be healthy before opening ingress' }
    }
    $held = Get-Content -Raw -Encoding UTF8 -LiteralPath $ingressState | ConvertFrom-Json
    foreach ($gateway in $held.enabled) {
        if ($gateway -notin $gateways) { throw 'Ingress settings changed during the hold' }
        if ((Get-ScheduledTask -TaskName $gateway).State -eq 'Disabled') { Enable-ScheduledTask -TaskName $gateway | Out-Null }
        if ((Get-ScheduledTask -TaskName $gateway).State -notin @('Running','Queued')) { Start-ScheduledTask -TaskName $gateway }
    }
    [IO.File]::Delete($ingressState)
}
function Stop-Realm {
    $s = Realm-State
    if ($s.listening.Count -and !$s.native_process) { throw 'Realm ports belong to a different process' }
    if (!$s.healthy -and ($s.listening.Count -or $s.task -in @('Running','Queued'))) {
        throw 'Cannot confirm native management; the realm and gateways were left running'
    }
    $headers = @{Authorization='Bearer ' + $env:OF_ADMIN_TOKEN}
    if ($s.healthy) {
        $null=Invoke-RestMethod "$adminUrl/v1/operations/realm.status" -Headers $headers -TimeoutSec $timeout
    }
    if ($s.healthy) {
        $null = Invoke-RestMethod "$adminUrl/v1/operations/realm.stop" -Method Post -Headers $headers -ContentType 'application/json' -Body '{}' -TimeoutSec $timeout
        Wait-Realm $false
    }
    foreach ($gateway in $gateways) {
        if ((Get-ScheduledTask -TaskName $gateway).State -in @('Running','Queued')) { Stop-ScheduledTask -TaskName $gateway }
    }
}
function Backup-Realm {
    $backups = Resolve-Setting 'backup_directory'
    [IO.Directory]::CreateDirectory($backups) | Out-Null
    $id = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssZ') + '-' + [guid]::NewGuid().ToString('N')
    $partial = Join-Path $backups ('.'+$id+'.partial')
    $final = Join-Path $backups $id
    [IO.Directory]::CreateDirectory($partial) | Out-Null
    $realmDump = Join-Path $partial 'realm.dump'
    & $binary --offline-operation state.backup --archive $realmDump
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $realmDump -PathType Leaf)) { throw 'Realm backup failed' }
    if ($env:OFSF_OPERATOR_DATABASE_URL) {
        $pg = if ($env:OFSF_PG_BIN) { Join-Path $env:OFSF_PG_BIN 'pg_dump.exe' } else { (Get-Command pg_dump.exe).Source }
        $opDump = Join-Path $partial 'operators.dump'
        $prior = $env:PGPASSWORD
        try {
            $uri = [UriBuilder]::new($env:OFSF_OPERATOR_DATABASE_URL)
            if ($uri.Scheme -notin @('postgres','postgresql')) { throw 'Expected a PostgreSQL operator database URI' }
            if ($uri.Password) { $env:PGPASSWORD = [Uri]::UnescapeDataString($uri.Password); $uri.Password='' }
            $options = foreach ($part in $uri.Query.TrimStart('?').Split('&')) {
                $key,$value = $part -split '=',2
                switch ([Uri]::UnescapeDataString($key)) {
                    'password' { $env:PGPASSWORD = [Uri]::UnescapeDataString($value) }
                    'sslpassword' { throw 'Use a password agent for encrypted PostgreSQL client keys' }
                    default { if ($part) { $part } }
                }
            }
            $uri.Query = ($options -join '&')
            & $pg -w -Fc -f $opDump -d $uri.Uri.AbsoluteUri
            if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $opDump -PathType Leaf)) { throw 'Operator backup failed' }
        } finally { $env:PGPASSWORD = $prior }
    }
    $hashes = foreach ($f in Get-ChildItem -LiteralPath $partial -File) { (Get-FileHash -LiteralPath $f.FullName).Hash.ToLower() + '  ' + $f.Name }
    [IO.File]::WriteAllLines((Join-Path $partial 'SHA256SUMS'),[string[]]$hashes)
    [IO.Directory]::Move($partial,$final)
    Write-Output $final
}
if ($Action -eq 'CheckStopped') {
    $s = Realm-State
    if ($s.listening.Count -or $s.task -in @('Running','Queued')) { throw 'Stop the realm and wait for its listeners to close before switching' }
    if ($gateways.Count -and (!(Test-Path -LiteralPath $ingressState) -or !(Closed-Ingress))) { throw 'Hold ingress before switching authorities' }
    return
}
if ($Action -eq 'Manager') { Start-Process "$adminUrl/" | Out-Null; return }
if ($Action -eq 'Status') {
    $s=Realm-State
    $tasks=foreach ($name in @($gateways)+@($cfg.monitor_tasks | Where-Object {$_})) {
        $item=Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
        [pscustomobject]@{name=$name;state=if($item){[string]$item.State}else{'missing'}}
    }
    $s | Add-Member -NotePropertyName services -NotePropertyValue @($tasks)
    $open=@(Listener-Table | Where-Object {$_.LocalPort -in @($cfg.gateway_ports)} | ForEach-Object LocalPort | Sort-Object -Unique)
    $s | Add-Member -NotePropertyName gateway_listeners -NotePropertyValue $open
    $summary=$null
    if ($s.healthy) {
        try {
            $token=$env:OF_ADMIN_TOKEN
            if ($cfg.environment_file) {
                $localEnv=Get-Content -Raw -Encoding UTF8 -LiteralPath (Resolve-Setting 'environment_file') | ConvertFrom-Json
                if ($localEnv.OF_ADMIN_TOKEN) { $token=$localEnv.OF_ADMIN_TOKEN }
            }
            $r=(Invoke-RestMethod "$adminUrl/v1/operations/realm.telemetry" -Headers @{Authorization='Bearer '+$token} -TimeoutSec 4).result
            $summary=[pscustomobject]@{accounts=$r.counts.accounts;online=$r.counts.online;connections=$r.capacity.used;
                capacity=$r.capacity.limit;workers=$r.runtime.worker_threads;db_lock_waiters=$r.database.lock_waiters}
        } catch { }
    }
    $s | Add-Member -NotePropertyName realm_summary -NotePropertyValue $summary
    $s; return
}
if ($Action -notin @('HoldIngress','OpenIngress') -and !(Test-Path -LiteralPath (Join-Path $ops 'native-authority.enabled'))) { throw 'Select the native authority before operating it' }
try {
if ($Action -notin @('HoldIngress','OpenIngress')) { Load-ServiceEnvironment }
if ($Action -eq 'Run') {
    $argv = @('--resources',(Resolve-Setting 'resources'),'--http',"127.0.0.1:$httpPort",'--game',"127.0.0.1:$gamePort") + @($cfg.arguments)
    # Start-Process accepts one Windows command line. Escape quotes and trailing
    # backslashes for CommandLineToArgvW rather than passing arguments to a shell.
    $quoted=foreach ($arg in $argv) {
        $escaped=[regex]::Replace([string]$arg,'(\\*)("|$)',{param($m)
            $slashes='\' * (2*$m.Groups[1].Length)
            if ($m.Groups[2].Value -eq '"') {return $slashes+'\"'}
            return $slashes
        })
        '"'+$escaped+'"'
    }
    $logs=Join-Path $root 'state\native-logs'
    [IO.Directory]::CreateDirectory($logs)|Out-Null
    $boot=[DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfffZ')+'-'+$PID
    $child=Start-Process -FilePath $binary -ArgumentList ($quoted -join ' ') -WorkingDirectory (Split-Path -Parent $binary) -WindowStyle Hidden -PassThru -Wait -RedirectStandardOutput (Join-Path $logs ($boot+'.stdout.log')) -RedirectStandardError (Join-Path $logs ($boot+'.stderr.log'))
    try { $rc=$child.ExitCode } finally { $child.Dispose() }
    if ($rc -ne 0) { throw "Native realm exited with status $rc" }
    return
}
$lock = [IO.File]::Open((Join-Path $ops 'native-realm-operation.lock'),'OpenOrCreate','ReadWrite','None')
try {
    switch ($Action) {
        Start { Start-Realm }
        Stop { Stop-Realm }
        Restart { Stop-Realm; Start-Realm }
        HoldIngress { Hold-Ingress }
        OpenIngress { Open-Ingress }
        Deploy {
            $settings = Join-Path $ops 'native-realm.json'
            if (!$ZipPath -and $ReleaseName -ceq 'previous') {
                $prior = Get-Content -Raw -Encoding UTF8 -LiteralPath ($settings+'.previous') | ConvertFrom-Json
                $nextBinary = if ([IO.Path]::IsPathRooted($prior.binary)) {$prior.binary} else {Join-Path $root $prior.binary}
                $nextResources = if ([IO.Path]::IsPathRooted($prior.resources)) {$prior.resources} else {Join-Path $root $prior.resources}
                if (!(Test-Path -LiteralPath $nextBinary -PathType Leaf) -or !(Test-Path -LiteralPath $nextResources -PathType Container)) {throw 'Previous release files unavailable'}
                if ($prior.release_sha256) {
                    $null = & (Join-Path $ops 'Stage-RealmRelease.ps1') -Root $root -ReleaseName $prior.release_sha256
                }
                $nextId = $prior.release_sha256
                $label = $prior.release_name
            } else {
                $selection = & (Join-Path $ops 'Stage-RealmRelease.ps1') -Root $root -ZipPath $ZipPath -ReleaseName $ReleaseName
                $nextBinary = Join-Path $selection.directory 'of-game-server.exe'
                $nextResources = Join-Path $selection.directory 'resources'
                $nextId = $selection.sha256
                $label = if ($ReleaseName -and $ReleaseName -ne $nextId) { $ReleaseName } else { $nextId }
            }
            if ($binary -ieq $nextBinary -and $cfg.release_sha256 -ceq $nextId) { Realm-State; return }
            $wasOpen = !(Test-Path -LiteralPath $ingressState)
            Stop-Realm
            Hold-Ingress
            Backup-Realm
            $cfg.binary = $nextBinary
            $cfg.resources = $nextResources
            $cfg | Add-Member -Force -NotePropertyName release_name -NotePropertyValue $label
            $cfg | Add-Member -Force -NotePropertyName release_sha256 -NotePropertyValue $nextId
            $next = $settings + '.' + [guid]::NewGuid().ToString('N') + '.new'
            [IO.File]::WriteAllText($next,($cfg|ConvertTo-Json -Depth 8),[Text.UTF8Encoding]::new($false))
            [IO.File]::Replace($next,$settings,($settings+'.previous'))
            $binary = Resolve-Setting 'binary'
            if (!$NoRestart) {
                Start-Realm
                if ($wasOpen) { Open-Ingress }
            }
            Realm-State
        }
        Backup {
            $wasRunning = (Realm-State).healthy
            Stop-Realm
            try { Backup-Realm } finally { if ($wasRunning -and !$NoRestart) { Start-Realm } }
        }
    }
} finally { $lock.Dispose() }
} finally {
    foreach ($name in $savedEnvironment.Keys) {
        if ($null -eq $savedEnvironment[$name]) { Remove-Item -LiteralPath ('Env:\'+$name) -ErrorAction SilentlyContinue }
        else { [Environment]::SetEnvironmentVariable($name,$savedEnvironment[$name],'Process') }
    }
}
