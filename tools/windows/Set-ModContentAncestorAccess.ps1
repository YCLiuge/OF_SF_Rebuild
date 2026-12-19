#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Config,
    [Parameter(Mandatory)][string[]]$Ancestor,
    [Parameter(Mandatory)][ValidateSet('Grant','Restore')][string]$Action
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$settings = Get-Content -LiteralPath $Config -Raw -Encoding UTF8 | ConvertFrom-Json
if ($settings.schema -ne 1 -or $settings.installRoot -notmatch '^[A-Za-z]:[\\/]') {
    throw 'Expected the reviewed local role installation path.'
}
$installRoot = [IO.Path]::GetFullPath($settings.installRoot).TrimEnd('\','/')
$service = 'OFSFModContent'
if ($option = $settings.PSObject.Properties['contentService']) { $service = [string]$option.Value }
if ($service -notmatch '^OFSFMod[A-Za-z0-9_-]{4,48}$') { throw 'Invalid content service name.' }
$sc = Join-Path $env:SystemRoot 'System32\sc.exe'
$raw = & $sc showsid $service
$reported = [regex]::Match(($raw -join ' '), '\bS-1-5-80-(?:[0-9]+-){4}[0-9]+\b')
if ($LASTEXITCODE -ne 0 -or -not $reported.Success) { throw 'Windows did not report the content service SID.' }
$serviceSid = $reported.Value
$section = [Security.AccessControl.AccessControlSections]::Access
$ace = [Security.AccessControl.FileSystemAccessRule]::new(
    [Security.Principal.SecurityIdentifier]::new($serviceSid),
    [Security.AccessControl.FileSystemRights]'ReadAttributes, Traverse',
    [Security.AccessControl.InheritanceFlags]::None,
    [Security.AccessControl.PropagationFlags]::None,
    [Security.AccessControl.AccessControlType]::Allow)
$journal = Join-Path (Split-Path -Parent $installRoot) 'mod-ops-content-ancestor-acl.json'

$paths = @(foreach ($name in $Ancestor) {
    if ($name -notmatch '^[A-Za-z]:[\\/]') { throw 'Use absolute local ancestor paths.' }
    $path = [IO.Path]::GetFullPath($name)
    $prefix = $path.TrimEnd('\','/') + '\'
    if (-not $installRoot.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase)) {
        throw "Directory is outside the parent chain of the content installation: $path"
    }
    $item = Get-Item -LiteralPath $path -Force
    if (-not $item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary directory: $path"
    }
    $item.FullName
})
if (@($paths | Sort-Object -Unique).Count -ne $paths.Count) { throw 'Duplicate ancestor directory.' }

function ReadAccess([string]$Path) {
    if ($PSVersionTable.PSEdition -eq 'Desktop') { return [IO.Directory]::GetAccessControl($Path, $section) }
    return Get-Acl -LiteralPath $Path
}

function WriteAccess([string]$Path, $Acl) {
    if ($PSVersionTable.PSEdition -eq 'Desktop') { [IO.Directory]::SetAccessControl($Path, $Acl) }
    else { Set-Acl -LiteralPath $Path -AclObject $Acl }
}

if ($Action -eq 'Grant' -and -not (Test-Path -LiteralPath $journal)) {
    $directories = @(foreach ($path in $paths) {
        $acl = ReadAccess $path
        $before = $acl.GetSecurityDescriptorSddlForm($section)
        $acl.AddAccessRule($ace)
        [ordered]@{path=$path; before=$before; after=$acl.GetSecurityDescriptorSddlForm($section)}
    })
    $temp = "$journal.$([Guid]::NewGuid().ToString('N')).tmp"
    $record = @{version=1; sid=$serviceSid; directories=$directories} | ConvertTo-Json -Depth 4
    [IO.File]::WriteAllText($temp, $record, [Text.UTF8Encoding]::new($false))
    [IO.File]::Move($temp, $journal)
}

$record = [IO.File]::ReadAllText($journal) | ConvertFrom-Json
if ($record.version -ne 1 -or $record.sid -ne $serviceSid -or
    ($record.directories.path -join '|') -ne ($paths -join '|')) {
    throw 'The ACL journal differs from the reviewed service and directories.'
}
foreach ($row in $record.directories) {
    $current = (ReadAccess $row.path).GetSecurityDescriptorSddlForm($section)
    if ($current -ne $row.before -and $current -ne $row.after) { throw "Directory ACL changed after journal creation: $($row.path)" }
}

function RestoreAccess($Row) {
    $acl = ReadAccess $Row.path
    $current = $acl.GetSecurityDescriptorSddlForm($section)
    if ($current -eq $Row.before) { return }
    if ($current -ne $Row.after) { throw "Directory ACL changed during rollback: $($Row.path)" }
    $acl.SetSecurityDescriptorSddlForm($Row.before, $section)
    WriteAccess $Row.path $acl
}

if ($Action -eq 'Restore') {
    $currentService = Get-Service -Name $service -ErrorAction SilentlyContinue
    if ($currentService -and $currentService.Status -ne 'Stopped') { throw 'Stop the content service before withdrawing its ancestor access.' }
    for ($i = $record.directories.Count - 1; $i -ge 0; $i--) { RestoreAccess $record.directories[$i] }
    Write-Output "Restored the journaled content ancestor ACLs from $journal"
    return
}

$changed = [Collections.Generic.List[object]]::new()
try {
    foreach ($row in $record.directories) {
        $acl = ReadAccess $row.path
        if ($acl.GetSecurityDescriptorSddlForm($section) -eq $row.after) { continue }
        $acl.AddAccessRule($ace)
        if ($acl.GetSecurityDescriptorSddlForm($section) -ne $row.after) {
            throw "Directory ACL changed during grant: $($row.path)"
        }
        WriteAccess $row.path $acl
        $changed.Add($row)
    }
} catch {
    $failure = $_
    for ($i = $changed.Count - 1; $i -ge 0; $i--) { RestoreAccess $changed[$i] }
    throw $failure
}
Write-Output "Applied $($changed.Count) content ancestor metadata ACLs. Rollback journal $journal"
