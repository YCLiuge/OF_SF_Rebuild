# Verify and stage a server ZIP or re-select a previously verified release by digest.
param([Parameter(Mandatory)][string]$Root,[string]$ZipPath,[string]$ReleaseName)
$ErrorActionPreference='Stop'
Set-StrictMode -Off
$base=Join-Path $Root 'releases\native-menu'
[IO.Directory]::CreateDirectory($base)|Out-Null
function Destination([string]$dir,[string]$name) {
    if (!$name -or $name -match '\\|:|^/|//|[\x00-\x1f]' -or
        @($name.Split('/')|Where-Object {$_ -in @('.','..','') -or $_ -match '[. ]$|^(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)'}).Count) {throw 'Invalid server package path'}
    $f=[IO.Path]::GetFullPath((Join-Path $dir ($name.Replace('/','\'))))
    if (!$f.StartsWith($dir+'\',[StringComparison]::OrdinalIgnoreCase)){throw 'Package path escaped its directory'}
    return $f
}
function Verify-Directory([string]$dir) {
    $declared=@{}
    foreach($line in [IO.File]::ReadAllLines((Join-Path $dir 'SHA256SUMS'))){
        if ($line -cnotmatch '^([0-9a-f]{64})  (.+)$'){throw 'Invalid release checksum manifest'}
        $digest=$matches[1];$name=$matches[2];$f=Destination $dir $name
        if ($name -ieq 'SHA256SUMS' -or $declared.ContainsKey($name)){throw 'Duplicate manifest entry'}
        $declared[$name]=$digest
        if ((Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash -ine $digest){throw "Release file digest mismatch: $name"}
    }
    if (@(Get-ChildItem -LiteralPath $dir -Recurse -File).Count -ne ($declared.Count+1)){throw 'Unexpected files in release directory'}
    foreach($need in 'of-game-server.exe','resources/data/Item.json','vcruntime140.dll','NATIVE-COVERAGE.json'){
        if (!$declared.ContainsKey($need)){throw "Incomplete server release: $need"}
    }
    $coverage=Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $dir 'NATIVE-COVERAGE.json')|ConvertFrom-Json
    if ($coverage.status -cne 'release' -or $coverage.executable_sha256 -ine $declared['of-game-server.exe']){throw 'Expected a release manifest for the staged binary'}
}
if ($ZipPath) {
    $zip=(Resolve-Path -LiteralPath $ZipPath).Path
    $id=(Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
} elseif ($ReleaseName -cmatch '^[0-9a-f]{64}$') { $id=$ReleaseName }
else {throw 'Use -ZipPath for an archive, or -ReleaseName with the SHA-256 of an installed release'}
$dir=Join-Path $base $id
if (!(Test-Path -LiteralPath $dir)) {
    if (!$ZipPath){throw 'Selected release is not installed'}
    $tmp=Join-Path $base ('.'+[guid]::NewGuid().ToString('N')+'.partial')
    [IO.Directory]::CreateDirectory($tmp)|Out-Null
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $stream=[IO.File]::Open($zip,'Open','Read','Read')
    try {
        $hasher=[Security.Cryptography.SHA256]::Create()
        try { $locked=[BitConverter]::ToString($hasher.ComputeHash($stream)).Replace('-','').ToLower() } finally { $hasher.Dispose() }
        if ($locked -cne $id){throw 'Input ZIP changed during staging'}
        $stream.Position=0
        $archive=[IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Read,$true)
        try {
            foreach($item in $archive.Entries) {
                $dest=Destination $tmp $item.FullName
                [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dest))|Out-Null
                [IO.Compression.ZipFileExtensions]::ExtractToFile($item,$dest,$false)
            }
        } finally { $archive.Dispose() }
    } finally { $stream.Dispose() }
    Verify-Directory $tmp
    [IO.Directory]::Move($tmp,$dir)
} else { Verify-Directory $dir }
[pscustomobject]@{sha256=$id;directory=$dir}
