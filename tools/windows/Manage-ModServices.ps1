#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Config,
    [ValidateSet('Plan','Prepare','GameIdentity','GameTaskXml','Install','Probe','Cutover','Rollback','RemovePreview')]
    [string]$Action = 'Plan',
    [ValidateSet('content','realtime')][string]$Role = 'content',
    [int]$GameProcessId
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$settings = @{}
(Get-Content -Raw -LiteralPath $Config | ConvertFrom-Json).PSObject.Properties |
    ForEach-Object { $settings[$_.Name] = $_.Value }
if ($settings.schema -ne 1) { throw 'Unsupported Mod operations configuration.' }

function Setting([string]$Key, [string]$Default = '') {
    if ($settings.Contains($Key)) { return [string]$settings[$Key] }
    return $Default
}

function FullPath([string]$Path) {
    if ($Path -notmatch '^[A-Za-z]:[\\/]') { throw "Expected an absolute local path: $Path" }
    [IO.Path]::GetFullPath($Path)
}

function SafePath([string]$Path, [switch]$AllowMissing) {
    for ($part = $Path; $part; $part = Split-Path -Parent $part) {
        $item = Get-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
        if (-not $item) {
            if (-not $AllowMissing) { throw "Missing path: $part" }
        } elseif ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Reparse point: $part"
        }
    }
}

function Run([string]$Program, [string[]]$Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new($Program)
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    # Preserve literal quotes and trailing backslashes through Windows argv decoding.
    $start.Arguments = ($Arguments | ForEach-Object {
        '"' + ($_ -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"'
    }) -join ' '
    $process = [Diagnostics.Process]::Start($start)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $err = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(90000)) { $process.Kill(); throw "Timed out: $Program" }
        $output = $out.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) { throw "$Program exited $($process.ExitCode). $($err.GetAwaiter().GetResult()) $output" }
        return $output.Trim()
    } finally { $process.Dispose() }
}

function Invoke-Sc([string[]]$Arguments) {
    Run (Join-Path $env:SystemRoot 'System32\sc.exe') $Arguments
}

function Detect-Sid([string]$Text, [string]$Prefix) {
    $match = [regex]::Match($Text, "$Prefix-(?:[0-9]+-){4}[0-9]+\b")
    if (-not $match.Success) { throw 'Windows did not report the expected dedicated service or task SID.' }
    return $match.Value
}

function ServiceName([string]$Kind) {
    $default = if ($Kind -eq 'content') { 'OFSFModContent' } else { 'OFSFModRealtime' }
    $name = Setting ($Kind + 'Service') $default
    if ($name -notmatch '^OFSFMod[A-Za-z0-9_-]{4,48}$') { throw "Invalid Mod service name: $name" }
    return $name
}

function WorkerSid([string]$Kind) {
    Detect-Sid (Invoke-Sc @('showsid', (ServiceName $Kind))) 'S-1-5-80'
}

function Endpoint([string]$Address, [switch]$Loopback) {
    if ($Address -notmatch '^(?:\[([0-9a-fA-F:.%]+)\]|([0-9.]+)):([0-9]{1,5})$') {
        throw "Invalid endpoint: $Address"
    }
    $hostText = if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
    $port = [int]$Matches[3]
    $ip = [Net.IPAddress]::None
    if (-not [Net.IPAddress]::TryParse($hostText, [ref]$ip) -or $port -lt 1 -or $port -gt 65535 -or
        ($Loopback -and -not [Net.IPAddress]::IsLoopback($ip))) {
        throw "Invalid endpoint: $Address"
    }
    return [Net.IPEndPoint]::new($ip, $port)
}

function Listen([string]$Kind, [bool]$Preview) {
    if ($Preview) { return Endpoint (Setting ($Kind + 'Preview')) -Loopback }
    return Endpoint (Setting ($Kind + 'Public'))
}

function FileSha256([string]$Path) {
    $sha = [Security.Cryptography.SHA256]::Create()
    $inputFile = [IO.File]::OpenRead($Path)
    try { return [BitConverter]::ToString($sha.ComputeHash($inputFile)).Replace('-', '') }
    finally { $inputFile.Dispose(); $sha.Dispose() }
}

function CheckHash([string]$Path, [string]$Digest) {
    SafePath $Path
    if ($Digest -notmatch '^[0-9a-fA-F]{64}$' -or (FileSha256 $Path) -ne $Digest) {
        throw "Release SHA-256 mismatch: $Path"
    }
}

function ExactNames([string]$Directory, [string[]]$Names) {
    SafePath $Directory
    $children = @(Get-ChildItem -LiteralPath $Directory -Force)
    if ($children.Count -ne $Names.Count) { throw "Unexpected entries under $Directory." }
    foreach ($child in $children) {
        if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            $Names -cnotcontains $child.Name) { throw "Unexpected entry: $($child.FullName)" }
    }
}

function SmallFile([string]$Path, [int]$Maximum) {
    SafePath $Path
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSIsContainer -or $item.Length -lt 1 -or $item.Length -gt $Maximum) {
        throw "Invalid metadata size: $Path"
    }
    return ,([IO.File]::ReadAllBytes($Path))
}

function HexBytes([string]$Hex) {
    $bytes = [byte[]]::new($Hex.Length / 2)
    for ($i = 0; $i -lt $bytes.Length; $i++) {
        $bytes[$i] = [Convert]::ToByte($Hex.Substring($i * 2, 2), 16)
    }
    return ,$bytes
}

function VerifySignedContent([string]$Directory, [switch]$Staged) {
    $realm = Setting 'realm'
    $channel = Setting 'signedChannel' 'stable'
    $generation = Setting 'signedGeneration'
    $sequence = Setting 'signedSequence'
    $digest = Setting 'signedManifestSha256'
    foreach ($part in @($realm, $channel, $generation)) {
        if ($part -cnotmatch '^[A-Za-z0-9_.-]{1,64}$' -or $part -in @('.', '..') -or $part.EndsWith('.')) {
            throw 'Use the reviewed realm, channel and signed generation.'
        }
    }
    if ($sequence -notmatch '^[1-9][0-9]{0,15}$' -or [long]$sequence -gt 9007199254740991 -or
        $digest -notmatch '^[0-9a-fA-F]{64}$') { throw 'Pin the reviewed signed sequence and manifest SHA-256.' }
    if (-not $Staged) { ExactNames $Directory @('manifests','objects') }
    $manifests = Join-Path $Directory 'manifests'
    ExactNames $manifests @($realm)
    $manifestRealm = Join-Path $manifests $realm
    ExactNames $manifestRealm @($channel)
    $route = Join-Path $manifestRealm $channel
    ExactNames $route @('current.json','current.sig')
    $raw = SmallFile (Join-Path $route 'current.json') (256KB)
    $sig = [Text.Encoding]::ASCII.GetString((SmallFile (Join-Path $route 'current.sig') 256)).Trim()
    $point = [Text.Encoding]::ASCII.GetString((SmallFile (FullPath (Setting 'publisherPublicKey')) 512)).Trim()
    if ($sig -cnotmatch '^[0-9a-f]{128}$' -or $point -cnotmatch '^04[0-9a-f]{128}$') {
        throw 'Expected a P-256 signature in P1363 format and an uncompressed public point.'
    }

    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = $sha.ComputeHash($raw) }
    finally { $sha.Dispose() }
    if ([BitConverter]::ToString($hash).Replace('-', '') -ne $digest) { throw 'Reviewed manifest SHA-256 differs.' }
    # BCRYPT_ECDSA_PUBLIC_P256_MAGIC ("ECS1"), little-endian coordinate size, then X and Y.
    $blob = [byte[]](@(0x45,0x43,0x53,0x31,32,0,0,0) + (HexBytes $point.Substring(2)))
    $key = [Security.Cryptography.CngKey]::Import($blob, [Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)
    try {
        $ecdsa = [Security.Cryptography.ECDsaCng]::new($key)
        try {
            if (-not $ecdsa.VerifyHash($hash, (HexBytes $sig))) { throw 'Signed content P-256 verification failed.' }
        } finally { $ecdsa.Dispose() }
    } finally { $key.Dispose() }

    $utf8 = [Text.UTF8Encoding]::new($false, $true)
    $manifest = ConvertFrom-Json $utf8.GetString($raw)
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    if ($manifest.schema -ne 1 -or $manifest.realm -cne $realm -or $manifest.channel -cne $channel -or
        $manifest.release_id -cne $generation -or [long]$manifest.sequence -ne [long]$sequence -or
        $manifest.issued_at -lt 1 -or $manifest.issued_at -gt ($now + 300) -or
        $manifest.expires_at -le [Math]::Max($now, $manifest.issued_at) -or
        @($manifest.objects).Count -lt 1 -or @($manifest.objects).Count -gt 512) {
        throw 'Manifest identity, validity period or object count does not match the reviewed release.'
    }
    $objects = @{}
    [long]$total = 0
    foreach ($item in $manifest.objects) {
        if ($item.sha256 -cnotmatch '^[0-9a-f]{64}$' -or $item.size -lt 0 -or $item.size -gt (512MB)) {
            throw 'Invalid signed object digest or size.'
        }
        if ($objects.ContainsKey($item.sha256)) {
            if ($objects[$item.sha256] -ne $item.size) { throw 'Conflicting signed object sizes.' }
        } else {
            $objects.Add($item.sha256, [long]$item.size)
            $total += $item.size
        }
    }
    if ($total -gt (2GB)) { throw 'Signed objects exceed the download limit.' }
    $objectRoot = Join-Path $Directory 'objects'
    ExactNames $objectRoot @($objects.Keys)
    foreach ($object in $objects.Keys) {
        $file = Join-Path $objectRoot $object
        $item = Get-Item -LiteralPath $file -Force
        if ($item.PSIsContainer -or $item.Length -ne $objects[$object]) { throw "Signed object size mismatch: $object" }
        CheckHash $file $object
    }
}

$root = FullPath (Setting 'installRoot')
$binary = FullPath (Setting 'binary')
$legacy = FullPath (Setting 'legacySource')
$exe = Join-Path $root 'bin\of-mod-service.exe'
$release = Join-Path $root 'content'
$roles = @('realtime','content')
if ((ServiceName 'realtime') -eq (ServiceName 'content')) { throw 'Roles require different service names.' }

function ServiceCommand([string]$Kind, [bool]$Preview) {
    $argsList = @($exe, $Kind, '--service-name', (ServiceName $Kind), '--listen',
                   (Listen $Kind $Preview).ToString(), '--drain-seconds', (Setting ($Kind + 'DrainSeconds') '10'))
    if ($Kind -eq 'content') {
        $argsList += @('--release-root', $release)
        if ($address = Setting 'contentHttp') { $argsList += @('--http-listen', (Endpoint $address -Loopback).ToString()) }
    } elseif ($address = Setting 'realtimeWs') {
        $argsList += @('--ws-listen', (Endpoint $address -Loopback).ToString())
    }
    foreach ($argument in $argsList) {
        if ($argument -match '["\r\n]' -or $argument.EndsWith('\')) { throw 'Unsafe service argument.' }
    }
    return (($argsList | ForEach-Object { '"' + $_ + '"' }) -join ' ')
}

function CopyTree([string]$From, [string]$To) {
    SafePath $From
    if (-not (Get-Item -LiteralPath $From).PSIsContainer) { throw "Expected source directory: $From" }
    foreach ($item in Get-ChildItem -LiteralPath $From -Force -Recurse) {
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse source: $($item.FullName)" }
    }
    [void][IO.Directory]::CreateDirectory($To)
    foreach ($item in Get-ChildItem -LiteralPath $From -Force) { Copy-Item -LiteralPath $item.FullName -Destination $To -Recurse }
}

function Prepare {
    SafePath $root -AllowMissing
    if ((Test-Path -LiteralPath $root) -or $root.StartsWith("$legacy\", [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Choose a fresh staging directory outside the old legacy tree.'
    }
    CheckHash $binary (Setting 'binarySha256')
    $stage = Join-Path (Split-Path -Parent $root) ('.mod-staging-' + [Guid]::NewGuid().ToString('N'))
    [void][IO.Directory]::CreateDirectory((Join-Path $stage 'bin'))
    $stagedExe = Join-Path $stage 'bin\of-mod-service.exe'
    [IO.File]::Copy($binary, $stagedExe)
    CheckHash $stagedExe (Setting 'binarySha256')
    $content = Join-Path $stage 'content'
    CopyTree $legacy (Join-Path $content 'legacy')
    if (-not (Test-Path -LiteralPath (Join-Path $content 'legacy\version.json') -PathType Leaf)) {
        throw "Expected the audited legacy version.json in $stage."
    }
    if ($signed = Setting 'signedReleaseRoot') {
        $signed = FullPath $signed
        VerifySignedContent $signed
        CopyTree (Join-Path $signed 'manifests') (Join-Path $content 'manifests')
        CopyTree (Join-Path $signed 'objects') (Join-Path $content 'objects')
        VerifySignedContent $content -Staged
    } elseif (Setting 'contentHttp') { throw "HTTP content requires a verified signed generation. Review $stage." }
    Run $stagedExe @('index-legacy','--release-root',$content) | Write-Host
    FileSha256 (Join-Path $content 'legacy-index.json') |
        Set-Content -LiteralPath (Join-Path $stage 'prepared.sha256') -Encoding ascii
    [IO.Directory]::Move($stage, $root)
    Write-Host "Prepared $root"
}

function Prepared {
    $record = Join-Path $root 'prepared.sha256'
    SafePath $record
    CheckHash $exe (Setting 'binarySha256')
    CheckHash (Join-Path $release 'legacy-index.json') (Get-Content -Raw -LiteralPath $record).Trim()
    if (Setting 'signedReleaseRoot') { VerifySignedContent $release -Staged }
}

function LockAcl([string]$Path, [string[]]$Readers) {
    SafePath $Path
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @('S-1-5-18','S-1-5-32-544') + $Readers) {
        $rights = if ($Readers -contains $sid) { 'ReadAndExecute' } else { 'FullControl' }
        $rule = [Security.AccessControl.FileSystemAccessRule]::new(
            [Security.Principal.SecurityIdentifier]::new($sid),
            [Security.AccessControl.FileSystemRights]$rights,
            [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit',
            [Security.AccessControl.PropagationFlags]::None,
            [Security.AccessControl.AccessControlType]::Allow)
        $acl.AddAccessRule($rule)
    }
    if ($PSVersionTable.PSEdition -eq 'Desktop') {
        [IO.Directory]::SetAccessControl($Path, $acl)
    } else {
        Set-Acl -LiteralPath $Path -AclObject $acl
    }
}

function ManagedEnvironment {
    if (-not (Setting 'realtimeWs')) { return }
    $pipe = Setting 'pipe'
    $realm = Setting 'realm'
    $module = Setting 'module'
    $gameSid = Setting 'gameTaskSid'
    if ($pipe -notmatch '^\\\\\.\\pipe\\[A-Za-z0-9_.-]{1,100}$' -or
        $realm -notmatch '^[A-Za-z0-9_.-]{1,64}$' -or $module -notmatch '^[A-Za-z0-9_.-]{1,64}$') {
        throw 'Managed mode requires local pipe, explicit realm and explicit module.'
    }
    if ($gameSid -notmatch '^S-1-5-(87|80)-(?:[0-9]+-){4}[0-9]+$') { throw 'Use the dedicated Game task or service SID.' }
    "OFSF_MOD_PIPE=$pipe"
    "OFSF_MOD_REALM=$realm"
    "OFSF_MOD_MODULE=$module"
    "OFSF_MOD_GAME_SID=$gameSid"
    if ((Setting 'gameExe') -or (Setting 'gameExeSha256')) {
        $image = FullPath (Setting 'gameExe')
        $digest = Setting 'gameExeSha256'
        CheckHash $image $digest
        "OFSF_MOD_GAME_EXE=$image"
        "OFSF_MOD_GAME_SHA256=$digest"
    }
}

function Registry([string]$Kind) { return "HKLM:\SYSTEM\CurrentControlSet\Services\$(ServiceName $Kind)" }

function Registered([string]$Kind) {
    $configured = Get-ItemPropertyValue -LiteralPath (Registry $Kind) -Name ImagePath
    if ($configured -ne (ServiceCommand $Kind $true) -and $configured -ne (ServiceCommand $Kind $false)) {
        throw "Service $(ServiceName $Kind) points to another release."
    }
    return $configured
}

function CheckProtocol([string]$Kind, [Net.IPEndPoint]$At) {
    $address = $At.Address
    if ($address.Equals([Net.IPAddress]::Any)) { $address = [Net.IPAddress]::Loopback }
    if ($address.Equals([Net.IPAddress]::IPv6Any)) { $address = [Net.IPAddress]::IPv6Loopback }
    $client = [Net.Sockets.TcpClient]::new($address.AddressFamily)
    try {
        $connecting = $client.ConnectAsync($address,$At.Port)
        if (-not $connecting.Wait(5000)) { throw "Timed out connecting to $At." }
        [void]$connecting.GetAwaiter().GetResult()
        $client.ReceiveTimeout = 5000
        $client.SendTimeout = 5000
        $stream = $client.GetStream()
        if ($Kind -eq 'realtime') {
            $reader = [IO.StreamReader]::new($stream)
            $writer = [IO.StreamWriter]::new($stream, [Text.UTF8Encoding]::new($false), 1024, $true)
            $writer.NewLine = [string][char]10
            $writer.AutoFlush = $true
            if ($reader.ReadLine() -notmatch '^WELCOME ') { throw 'Expected legacy WELCOME.' }
            $hello = @{nick = ('health-' + [Guid]::NewGuid().ToString('N').Substring(0, 12))} | ConvertTo-Json -Compress
            $writer.WriteLine("HELLO $hello")
            if ($reader.ReadLine() -notmatch '^OK ') { throw 'Legacy HELLO failed.' }
            $writer.WriteLine('PING {"id":17}')
            if ($reader.ReadLine() -notmatch '^PONG (.+)$' -or (ConvertFrom-Json $Matches[1]).id -ne 17) { throw 'Legacy PING failed.' }
        } else {
            $name = [Text.Encoding]::UTF8.GetBytes('version.json')
            $length = [BitConverter]::GetBytes([Net.IPAddress]::HostToNetworkOrder([int]$name.Length))
            $stream.Write($length, 0, $length.Length)
            $stream.Write($name, 0, $name.Length)
            $reader = [IO.BinaryReader]::new($stream)
            $status = $reader.ReadByte()
            $size = [Net.IPAddress]::NetworkToHostOrder($reader.ReadInt32())
            if ($status -ne 0 -or $size -lt 1 -or $size -gt (4MB)) { throw 'Invalid legacy version.json reply.' }
            $payload = $reader.ReadBytes($size)
            $expected = [IO.File]::ReadAllBytes((Join-Path $release 'legacy\version.json'))
            $sha = [Security.Cryptography.SHA256]::Create()
            try {
                if ($payload.Length -ne $size -or
                    [Convert]::ToBase64String($sha.ComputeHash($payload)) -cne
                    [Convert]::ToBase64String($sha.ComputeHash($expected))) {
                    throw 'Legacy version.json differs from the prepared release.'
                }
            } finally { $sha.Dispose() }
        }
    } finally { $client.Dispose() }
}

function Probe([string]$Kind, [bool]$Preview) {
    $null = Registered $Kind
    $service = Get-CimInstance Win32_Service -Filter "Name='$(ServiceName $Kind)'"
    $at = Listen $Kind $Preview
    if (-not $service -or $service.State -ne 'Running' -or -not $service.ProcessId) { throw 'SCM worker is not running.' }
    $listeners = Get-NetTCPConnection -State Listen -LocalPort $at.Port -ErrorAction SilentlyContinue |
        Where-Object OwningProcess -eq $service.ProcessId
    if (-not $listeners) { throw "The SCM process does not own $at." }
    CheckProtocol $Kind $at
    Invoke-Sc @('qsidtype', (ServiceName $Kind)) | Write-Host
    Write-Host "$(ServiceName $Kind) passed its legacy protocol probe on $at."
}

function Install {
    Prepared
    $environment = @(ManagedEnvironment)
    foreach ($kind in $roles) {
        if (Get-Service -Name (ServiceName $kind) -ErrorAction SilentlyContinue) { throw "Service exists: $(ServiceName $kind)" }
    }
    $created = @()
    try {
        foreach ($kind in $roles) {
            $name = ServiceName $kind
            $account = if ($kind -eq 'realtime') { 'NT AUTHORITY\LocalService' } else { "NT SERVICE\$name" }
            Invoke-Sc @('create',$name,'binPath=',(ServiceCommand $kind $true),'start=','demand','type=','own','obj=',$account) | Write-Host
            $created += $kind
            Invoke-Sc @('sidtype',$name,'unrestricted') | Write-Host
            if ($kind -eq 'realtime' -and $environment.Count) {
                New-ItemProperty -LiteralPath (Registry $kind) -Name Environment -PropertyType MultiString -Value ([string[]]$environment) | Out-Null
            }
        }
        $rt = WorkerSid 'realtime'
        $files = WorkerSid 'content'
        LockAcl $root @($rt,$files)
        LockAcl (Join-Path $root 'bin') @($rt,$files)
        LockAcl $release @($files)
        foreach ($folder in @((Join-Path $root 'bin'),$release)) {
            Run (Join-Path $env:SystemRoot 'System32\icacls.exe') @((Join-Path $folder '*'),'/reset','/T','/Q') | Out-Null
        }
        foreach ($kind in $roles) { Start-Service (ServiceName $kind); Probe $kind $true }
    } catch {
        foreach ($kind in $created) {
            try { Stop-Service (ServiceName $kind) -ErrorAction SilentlyContinue; Invoke-Sc @('delete',(ServiceName $kind)) | Out-Null }
            catch { Write-Warning $_ }
        }
        throw
    }
}

function Parts([string]$Task) {
    if (-not $Task.StartsWith('\') -or $Task.EndsWith('\')) { throw "Use the full scheduled task path: $Task" }
    $slash = $Task.LastIndexOf('\')
    return @($Task.Substring(0,$slash+1), $Task.Substring($slash+1))
}

function TaskFor([string]$Name) {
    $split = Parts $Name
    Get-ScheduledTask -TaskPath $split[0] -TaskName $split[1]
}

function OldTask([string]$Kind) {
    $task = TaskFor (Setting ($Kind + 'LegacyTask'))
    $expected = FullPath (Setting ($Kind + 'LegacyAction'))
    $literalArgument = '(?i)(?:^|[\s"])' + [regex]::Escape($expected) + '(?:$|[\s"])'
    $matchesAction = @($task.Actions | Where-Object {
        $_.Arguments -match $literalArgument -or $_.Execute -eq $expected
    })
    if ($matchesAction.Count -ne 1) { throw "Expected the task to invoke $expected exactly once." }
    return $task
}

function GameIdentity {
    if ($GameProcessId -lt 1) { throw 'Provide -GameProcessId for the actual Game executable.' }
    $image = FullPath (Setting 'gameExe')
    if ($digest = Setting 'gameExeSha256') { CheckHash $image $digest }
    $sid = & (Join-Path $PSScriptRoot 'Get-GameModTaskSid.ps1') -GameProcessId $GameProcessId -GameExe $image
    if ((Setting 'gameTaskSid') -and (Setting 'gameTaskSid') -ne $sid) {
        throw 'The live Game task SID differs from the reviewed configuration.'
    }
    return $sid
}

function GameTaskXml {
    Prepared
    $name = Setting 'gameTask'
    $task = TaskFor $name
    $split = Parts $name
    $original = Export-ScheduledTask -TaskPath $split[0] -TaskName $split[1]
    $document = [Xml.XmlDocument]::new()
    $document.PreserveWhitespace = $true
    $document.LoadXml($original)
    $principals = $document.SelectNodes("/*[local-name()='Task']/*[local-name()='Principals']/*[local-name()='Principal']")
    if ($principals.Count -ne 1) { throw 'Expected one Game task principal.' }
    $principal = $principals[0]
    $user = $principal.SelectSingleNode("*[local-name()='UserId']").InnerText
    if (-not $user.StartsWith('S-1-')) {
        $user = [Security.Principal.NTAccount]::new($user).Translate([Security.Principal.SecurityIdentifier]).Value
    }
    if ($user -ne 'S-1-5-19') { throw 'Expected the existing Game task to use LocalService.' }
    $mode = $principal.SelectSingleNode("*[local-name()='ProcessTokenSidType']")
    if ($null -eq $mode -or $mode.InnerText -eq 'Unrestricted') {
        Write-Host 'The Game task already requests the default or explicit unrestricted task SID.'
        return
    }
    if ($mode.InnerText -ne 'None') { throw 'Unexpected explicit Game task SID type.' }
    $before = Join-Path $root 'game-task.original.xml'
    $after = Join-Path $root 'game-task.unrestricted.xml'
    if ((Test-Path -LiteralPath $before) -or (Test-Path -LiteralPath $after)) { throw 'An audit XML pair already exists.' }
    $original | Set-Content -LiteralPath $before -Encoding unicode
    $mode.InnerText = 'Unrestricted'
    $document.OuterXml | Set-Content -LiteralPath $after -Encoding unicode
    Write-Host "Prepared an audit copy and a copy changing only the Game task SID type at $root."
}

function StatePath([string]$Kind) { Join-Path $root ($Kind + '-cutover.json') }

function WaitFree([int]$Port) {
    $until = [DateTime]::UtcNow.AddSeconds(15)
    do {
        $sockets = @(Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue)
        if ($sockets.Count -eq 0) { return }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $until)
    throw "Port $Port is still held by PID $($sockets.OwningProcess -join ',')."
}

function Rollback([string]$Kind) {
    $null = Registered $Kind
    $record = StatePath $Kind
    SafePath $record
    $state = Get-Content -LiteralPath $record -Raw | ConvertFrom-Json
    if ($state.service -ne (ServiceName $Kind) -or $state.task -ne (Setting ($Kind + 'LegacyTask'))) { throw 'Rollback record does not match the role.' }
    $task = OldTask $Kind
    Stop-Service $state.service
    Invoke-Sc @('config',$state.service,'binPath=',(ServiceCommand $Kind $true),'start=','demand') | Write-Host
    if ($state.enabled) { Enable-ScheduledTask -InputObject $task | Out-Null }
    else { Disable-ScheduledTask -InputObject $task | Out-Null }
    if ($state.enabled -and $state.running -and (TaskFor $state.task).State -ne 'Running') {
        WaitFree (Listen $Kind $false).Port
        Start-ScheduledTask -InputObject $task
    }
    Write-Host "Restored the $Kind legacy task state."
}

function Cutover([string]$Kind) {
    Prepared
    Probe $Kind $true
    $task = OldTask $Kind
    $record = StatePath $Kind
    if (Test-Path -LiteralPath $record) { throw "Cutover record already exists: $record" }
    $state = @{schema = 1; service = (ServiceName $Kind); task = (Setting ($Kind + 'LegacyTask'));
               enabled = [bool]$task.Settings.Enabled; running = ($task.State -eq 'Running')}
    $split = Parts $state.task
    Export-ScheduledTask -TaskPath $split[0] -TaskName $split[1] |
        Set-Content -LiteralPath (Join-Path $root ($Kind + '-legacy-task.xml')) -Encoding unicode
    $state | ConvertTo-Json | Set-Content -LiteralPath "$record.tmp" -Encoding utf8
    [IO.File]::Move("$record.tmp", $record)
    try {
        Disable-ScheduledTask -InputObject $task | Out-Null
        if ($state.running) { Stop-ScheduledTask -InputObject $task }
        WaitFree (Listen $Kind $false).Port
        Stop-Service $state.service
        Invoke-Sc @('config',$state.service,'binPath=',(ServiceCommand $Kind $false),'start=','auto') | Write-Host
        Start-Service $state.service
        Probe $Kind $false
    } catch {
        $failed = $_
        try { Rollback $Kind } catch { Write-Warning "Recovery needs the rollback record $record. $_" }
        throw $failed
    }
}

function Plan {
    CheckHash $binary (Setting 'binarySha256')
    SafePath $legacy
    foreach ($kind in $roles) {
        [pscustomobject]@{Role=$kind; Service=(ServiceName $kind); ServiceSid=(WorkerSid $kind);
            LegacyTask=(Setting ($kind + 'LegacyTask')); Preview=(ServiceCommand $kind $true);
            AfterCutover=(ServiceCommand $kind $false)} | Format-List | Out-Host
    }
    if ($name = Setting 'gameTask') {
        $task = TaskFor $name
        try {
            $taskSid = Detect-Sid (Run (Join-Path $env:SystemRoot 'System32\schtasks.exe') @('/ShowSid','/TN',$name)) 'S-1-5-87'
        } catch {
            if ($GameProcessId -gt 0) { $taskSid = GameIdentity }
            else {
                $taskSid = Setting 'gameTaskSid'
                Write-Warning 'Task Scheduler did not expose /ShowSid. Use GameIdentity with the live Game process to verify gameTaskSid.'
            }
        }
        if ((Setting 'gameTaskSid') -and $taskSid -ne (Setting 'gameTaskSid')) { throw 'Configured Game SID does not match Task Scheduler.' }
        [pscustomobject]@{GameTask=$name; UserId=$task.Principal.UserId;
            SidType=$task.Principal.ProcessTokenSidType; GameTaskSid=$taskSid} | Format-List | Out-Host
    }
    if (Setting 'realtimeWs') {
        $null = @(ManagedEnvironment)
        [pscustomobject]@{OFSF_MOD_PIPE=(Setting 'pipe'); OFSF_MOD_REALM=(Setting 'realm'); OFSF_MOD_MODULE=(Setting 'module');
            OFSF_MOD_SERVICE_SID=(WorkerSid 'realtime'); OFSF_MOD_CAPABILITIES='chat.public.send'} | Format-List | Out-Host
    }
}

switch ($Action) {
    'Plan' { Plan }
    'Prepare' { Prepare }
    'GameIdentity' { GameIdentity }
    'GameTaskXml' { GameTaskXml }
    'Install' { Install }
    'Probe' { Probe $Role ((Registered $Role) -eq (ServiceCommand $Role $true)) }
    'Cutover' { Cutover $Role }
    'Rollback' { Rollback $Role }
    'RemovePreview' {
        if ((Test-Path -LiteralPath (StatePath $Role)) -or (Registered $Role) -ne (ServiceCommand $Role $true)) {
            throw 'Only a service still configured for preview can be removed.'
        }
        Stop-Service (ServiceName $Role)
        Invoke-Sc @('delete',(ServiceName $Role)) | Write-Host
    }
}
