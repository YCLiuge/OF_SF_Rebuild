# Stage changes only the local installation selected by the operator.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$ServerRoot,
    [Parameter(Mandatory)][ValidateSet('Stage','UseNative','UseLegacy','RestoreFiles')][string]$Action,
    [string]$Config
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Off
$root = (Resolve-Path -LiteralPath $ServerRoot).Path
$ops = Join-Path $root 'ops'
$settings = Join-Path $ops 'native-realm.json'
$runner = Join-Path $ops 'NativeRealm.ps1'
$flag = Join-Path $ops 'native-authority.enabled'
$sources = @('ops\run-task.ps1','ops\Manage-Server.ps1','OF_SF_Manager.cmd')
$encoding = [Text.UTF8Encoding]::new($true)
$lock = [IO.File]::Open((Join-Path $ops 'native-realm-operation.lock'),'OpenOrCreate','ReadWrite','None')
function Read-Original([string]$path) {
    $bytes = [IO.File]::ReadAllBytes($path)
    $decoder = [Text.UTF8Encoding]::new($false,$true)
    try { return $decoder.GetString($bytes).TrimStart([char]0xfeff) }
    catch [Text.DecoderFallbackException] { return [Text.Encoding]::Default.GetString($bytes) }
}
function Patched-Bytes([string]$relative,[string]$original) {
    if ($relative -eq 'OF_SF_Manager.cmd') {
        $prefix = "@if exist `"%~dp0ops\native-authority.enabled`" (`r`n@powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"%~dp0ops\NativeRealm.ps1`" -ServerRoot `"%~dp0.`" -Action Manager`r`n@exit /b`r`n)`r`n"
        return ,([byte[]]([Text.Encoding]::ASCII.GetBytes($prefix) + [IO.File]::ReadAllBytes($original)))
    }
    $source = Read-Original $original
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseInput($source,[ref]$null,[ref]$errors)
    if ($errors -or !$ast.ParamBlock) { throw "Unsupported PowerShell entry point: $relative" }
    $params = @($ast.ParamBlock.Parameters | ForEach-Object { $_.Name.VariablePath.UserPath })
    $insert = $ast.ParamBlock.Extent.EndOffset
    if ($relative -like '*run-task*') {
        if ('Role' -notin $params) { throw 'Scheduled task launcher needs its original Role parameter' }
        # Preserve the exact service-account environment and the original Gateway role.
        # Insert inside the Realm branch immediately before its final Python launch.
        $starts=@($ast.FindAll({param($c) $c -is [Management.Automation.Language.CommandAst] -and
            $c.InvocationOperator -eq 'Ampersand' -and @($c.CommandElements | Where-Object {$_.Value -ceq 'start'}).Count -gt 0},$true))
        if ($starts.Count -ne 1 -or $starts[0].Parent.Parent -isnot [Management.Automation.Language.StatementBlockAst]) { throw 'Could not identify a single legacy Realm start command' }
        $insert=$starts[0].Parent.Extent.StartOffset
        $guard = @'
if ($Role -eq 'Realm' -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'native-authority.enabled'))) {
    & (Join-Path $PSScriptRoot 'NativeRealm.ps1') -ServerRoot (Split-Path -Parent $PSScriptRoot) -Action Run
    return
}
'@
    } else {
        if ('Action' -notin $params -or 'NoRestart' -notin $params) { throw 'Unsupported manager arguments' }
        $guard = @'
if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'native-authority.enabled')) {
    & (Join-Path $PSScriptRoot 'NativeRealm.ps1') -ServerRoot (Split-Path -Parent $PSScriptRoot) -Action $Action -NoRestart:$NoRestart -ZipPath $ZipPath -ReleaseName $ReleaseName
    return
}
'@
    }
    $text = $source.Insert($insert,("`r`n"+$guard+"`r`n"))
    return ,([byte[]]($encoding.GetPreamble() + $encoding.GetBytes($text)))
}
function Same-Bytes([byte[]]$bytes,[string]$path) {
    $algo = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($algo.ComputeHash($bytes)) -ceq [BitConverter]::ToString($algo.ComputeHash([IO.File]::ReadAllBytes($path))) }
    finally { $algo.Dispose() }
}
function Save-File([string]$dest,[byte[]]$bytes,[string]$backup) {
    if ((Test-Path -LiteralPath $dest) -and (Same-Bytes $bytes $dest)) { return }
    $tmp = $dest + '.' + [guid]::NewGuid().ToString('N') + '.new'
    [IO.File]::WriteAllBytes($tmp,$bytes)
    try {
        if (Test-Path -LiteralPath $dest) {
            if ($backup) { [IO.File]::Replace($tmp,$dest,$backup) }
            else {
                $prev=$tmp+'.prev'
                [IO.File]::Replace($tmp,$dest,$prev)
                [IO.File]::Delete($prev)
            }
        } else { [IO.File]::Move($tmp,$dest) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}
try {
    if ($Action -eq 'Stage') {
        if (Test-Path -LiteralPath $flag) { throw 'Switch only after stopping the active authority' }
        if (!$Config) { throw 'Provide the native realm settings file with -Config' }
        $cfg = Get-Content -Raw -Encoding UTF8 -LiteralPath $Config | ConvertFrom-Json
        if (!$cfg.realm_task -or !$cfg.binary -or !$cfg.http_port -or !$cfg.game_port -or !$cfg.admin_port) { throw 'Incomplete native realm settings' }
        $prepared = foreach ($name in $sources) {
            $dest = Join-Path $root $name
            $backup = $dest+'.before-native'
            $orig = if (Test-Path -LiteralPath $backup) { $backup } else { $dest }
            $new = Patched-Bytes $name $orig
            if ($orig -eq $backup -and !(Same-Bytes $new $dest)) { throw "Locally edited entry point: $name" }
            [pscustomobject]@{dest=$dest;backup=$backup;bytes=$new}
        }
        Save-File $settings ([IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $Config).Path)) ''
        Save-File $runner ([IO.File]::ReadAllBytes((Join-Path $PSScriptRoot 'NativeRealm.ps1'))) ''
        Save-File (Join-Path $ops 'Stage-RealmRelease.ps1') ([IO.File]::ReadAllBytes((Join-Path $PSScriptRoot 'Stage-RealmRelease.ps1'))) ''
        foreach ($entry in $prepared) { Save-File $entry.dest $entry.bytes $entry.backup }
    } elseif ($Action -eq 'RestoreFiles') {
        if (Test-Path -LiteralPath $flag) { throw 'Select the legacy backend before restoring files' }
        $changed = foreach ($name in $sources) {
            $dest = Join-Path $root $name
            $backup = $dest+'.before-native'
            if (!(Test-Path -LiteralPath $backup)) { continue }
            $new = Patched-Bytes $name $backup
            $old = [IO.File]::ReadAllBytes($backup)
            if (!(Same-Bytes $new $dest) -and !(Same-Bytes $old $dest)) { throw "Locally edited entry point: $name" }
            [pscustomobject]@{dest=$dest;backup=$backup;bytes=$old}
        }
        foreach ($entry in $changed) {
            Save-File $entry.dest $entry.bytes ''
            [IO.File]::Delete($entry.backup)
        }
    } else {
        $toNative = $Action -eq 'UseNative'
        if ((Test-Path -LiteralPath $flag) -eq $toNative) { return }
        foreach ($name in $sources) {
            $dest=Join-Path $root $name
            if (!(Same-Bytes (Patched-Bytes $name ($dest+'.before-native')) $dest)) { throw "Stage or restore the managed entry point: $name" }
        }
        $cfg = Get-Content -Raw -Encoding UTF8 -LiteralPath $settings | ConvertFrom-Json
        $task = [string]$cfg.realm_task
        & $runner -ServerRoot $root -Action CheckStopped
        $wasEnabled = (Get-ScheduledTask -TaskName $task).State -ne 'Disabled'
        if ($wasEnabled) { Disable-ScheduledTask -TaskName $task | Out-Null }
        try {
            & $runner -ServerRoot $root -Action CheckStopped
            if ($toNative) { Save-File $flag ([Text.Encoding]::ASCII.GetBytes("native`n")) '' }
            else { [IO.File]::Delete($flag) }
        } finally { if ($wasEnabled) { Enable-ScheduledTask -TaskName $task | Out-Null } }
    }
} finally { $lock.Dispose() }
