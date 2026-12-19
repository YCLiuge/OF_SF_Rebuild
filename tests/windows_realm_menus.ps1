# The original r13.33 entry signatures run in a scratch directory. Only the
# scheduler is simulated; listeners, Rust startup/shutdown and backups are real.
param([string]$Root,[string]$Tools,[string]$Settings)
$ErrorActionPreference='Stop'
$ops=Join-Path $Root 'ops'
$manage=Join-Path $ops 'Manage-Server.ps1'
$run=Join-Path $ops 'run-task.ps1'
$ctl=Join-Path $ops 'NativeRealm.ps1'
$installer=Join-Path $Tools 'Install-NativeRealmMenus.ps1'
$global:fixtureTasks=@{realm='Ready';gateway='Running'}
$global:fixtureProcess=$null
function global:Get-ScheduledTask([string]$TaskName) {
    if ($TaskName -eq 'realm' -and $global:fixtureTasks.realm -eq 'Running' -and $global:fixtureProcess.HasExited) {$global:fixtureTasks.realm='Ready'}
    [pscustomobject]@{State=$global:fixtureTasks[$TaskName]}
}
function global:Disable-ScheduledTask([string]$TaskName) {$global:fixtureTasks[$TaskName]='Disabled'}
function global:Enable-ScheduledTask([string]$TaskName) {$global:fixtureTasks[$TaskName]='Ready'}
function global:Stop-ScheduledTask([string]$TaskName) {
    if ($TaskName -eq 'realm') {throw 'tests require graceful realm stop'}
    if ($global:fixtureTasks[$TaskName] -ne 'Disabled') {$global:fixtureTasks[$TaskName]='Ready'}
}
function global:Start-ScheduledTask([string]$TaskName) {
    if ($global:fixtureTasks[$TaskName] -eq 'Disabled'){throw 'disabled task was started'}
    if ($TaskName -eq 'realm') {
        $global:fixtureProcess=Start-Process powershell.exe -ArgumentList ('-NoProfile -ExecutionPolicy Bypass -File "'+$run+'" -Role Realm') -WorkingDirectory $root -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $root 'stdout') -RedirectStandardError (Join-Path $root 'stderr')
    }
    $global:fixtureTasks[$TaskName]='Running'
}
function Assert([bool]$ok,[string]$label) {if (!$ok){throw $label}}
function Refuse([scriptblock]$f) {try {&$f;return $false} catch {return $true}}
$before=@{}
$originalDatabase=$env:OFSF_DATABASE_URL
$originalToken=$env:OF_ADMIN_TOKEN
foreach($f in @($manage,$run,(Join-Path $Root 'OF_SF_Manager.cmd'))){$before[$f]=(Get-FileHash -LiteralPath $f).Hash}
try {
    & $installer -ServerRoot $Root -Action Stage -Config $Settings
    & $installer -ServerRoot $Root -Action Stage -Config $Settings
    Assert ((&$manage -Action Status) -eq 'legacy-Status') 'staging changed existing menu'
    Assert ((&$run -Role Realm) -eq 'legacy-Realm') 'staging changed boot'
    Assert (Refuse {&$installer -ServerRoot $Root -Action UseNative}) 'cutover allowed exposed gateways'
    & $ctl -ServerRoot $Root -Action HoldIngress
    & $installer -ServerRoot $Root -Action UseNative
    Assert ((&$run -Role Gateway) -eq 'legacy-Gateway') 'gateway role did not fall through'
    Assert (Refuse {&$manage -Action Deploy}) 'unspecified server deploy was allowed'
    & $manage -Action Start
    $started=&$manage -Action Status
    Assert ($started.healthy -and $started.ingress_held -and $global:fixtureTasks.gateway -eq 'Disabled') 'private start failed'
    Assert ($started.realm_summary.workers -eq 2 -and $started.realm_summary.capacity -gt 0 -and $started.services[0].name -eq 'gateway') 'missing runtime or gateway status'
    Assert ($env:OF_ADMIN_TOKEN -ceq $originalToken -and $env:OFSF_DATABASE_URL -ceq $originalDatabase) 'private service env escaped into caller'
    Assert (@(Get-ChildItem -LiteralPath (Join-Path $root 'state\native-logs') -File -Filter '*.log').Count -ge 2) 'missing native process diagnostic logs'
    $c=Get-Content -Raw $Settings|ConvertFrom-Json
    $discovery=Invoke-RestMethod ("http://127.0.0.1:"+$c.http_port+"/local/v1/region") -TimeoutSec 3
    Assert ($discovery.game_host -eq 'menu-test.example') 'original service environment lost'
    Assert (Refuse {&$installer -ServerRoot $Root -Action UseLegacy}) 'live rollback was allowed'
    & $ctl -ServerRoot $Root -Action OpenIngress
    Assert ($global:fixtureTasks.gateway -eq 'Running') 'gateway not restored'
    $first=$global:fixtureProcess.Id
    & $manage -Action Restart
    Assert ((&$manage -Action Status).healthy -and $first -ne $global:fixtureProcess.Id) 'menu restart failed'
    & $manage -Action Backup
    Assert ((&$manage -Action Status).healthy) 'backup did not restore service'
    & $manage -Action Backup -NoRestart
    Assert (!(& $manage -Action Status).listening.Count) 'NoRestart failed'
    & $manage -Action Start
    $release=@(&$manage -Action Deploy -ZipPath (Join-Path $Root 'operator-test.zip') -ReleaseName 'release-A')|Select-Object -Last 1
    Assert ($release.release_sha256 -match '^[0-9a-f]{64}$' -and $release.release_name -eq 'release-A' -and $release.healthy -and !$release.ingress_held) 'native server release deployment failed'
    & $manage -Action Deploy -ReleaseName previous -NoRestart
    Assert (!(& $manage -Action Status).listening.Count -and (Get-Content -Raw -LiteralPath (Join-Path $ops 'native-realm.json')|ConvertFrom-Json).binary -eq $c.binary) 'previous native binary not restored'
    & $manage -Action Start
    & $ctl -ServerRoot $Root -Action HoldIngress
    & $manage -Action Stop
    & $installer -ServerRoot $Root -Action UseLegacy
    Assert ((&$manage -Action Status) -eq 'legacy-Status' -and (&$run -Role Realm) -eq 'legacy-Realm') 'rollback did not restore legacy routing'
    & $installer -ServerRoot $Root -Action RestoreFiles
    foreach($p in $before.Keys){Assert ((Get-FileHash -LiteralPath $p).Hash -eq $before[$p]) 'original file changed after rollback'}
    Write-Output 'PASS original launch environment, held ingress, five native menus, ZIP deploy and rollback, pristine legacy restoration'
} finally {
    if ($global:fixtureProcess -and !$global:fixtureProcess.HasExited) {
        try { & $ctl -ServerRoot $root -Action Stop } catch { }
        $children=@(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($global:fixtureProcess.Id)")
        foreach($p in $children){if($p.ExecutablePath -and $p.ExecutablePath.StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase)){Stop-Process -Id $p.ProcessId -ErrorAction SilentlyContinue}}
        $global:fixtureProcess.WaitForExit(4000)|Out-Null
    }
}
