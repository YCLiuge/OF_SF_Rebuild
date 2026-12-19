[CmdletBinding()]
param([string]$OutputDirectory)

$ErrorActionPreference = 'Stop'
if (!$OutputDirectory) { $OutputDirectory = Join-Path $PSScriptRoot '..\..\dist' }
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (!(Test-Path -LiteralPath $vswhere)) { throw 'Install Visual Studio C++ Build Tools for x64.' }
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'MSVC x64 compiler not found.' }
$vc = Get-ChildItem -Directory (Join-Path $vs 'VC\Tools\MSVC') | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
$kits = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots').KitsRoot10
$sdk = Get-ChildItem -Directory (Join-Path $kits 'Include') | Where-Object { Test-Path (Join-Path $_.FullName 'um\winhttp.h') } | Sort-Object { [version]$_.Name } -Descending | Select-Object -First 1
if (!$sdk) { throw 'Windows 10 or 11 SDK not found.' }

$bin = Join-Path $vc.FullName 'bin\Hostx64\x64'
$rc = Join-Path $kits "bin\$($sdk.Name)\x64\rc.exe"
$obj = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\target\desktop-manager'))
$out = [IO.Path]::GetFullPath($OutputDirectory)
$null = New-Item -ItemType Directory -Force $obj, $out
$includes = @((Join-Path $vc.FullName 'include'))
$includes += @('ucrt','shared','um','winrt') | ForEach-Object { Join-Path $sdk.FullName $_ }
$libraries = @((Join-Path $vc.FullName 'lib\x64'))
$libraries += @('ucrt\x64','um\x64') | ForEach-Object { Join-Path $kits "Lib\$($sdk.Name)\$_" }
$source = 'manager.cpp','connection_view.cpp','endpoint.cpp','ssh_transport.cpp'
$exe = Join-Path $out 'OF_SF_Manager.exe'
$oldInclude, $oldLib = $env:INCLUDE, $env:LIB
Push-Location $PSScriptRoot
try {
    $env:INCLUDE = $includes -join ';'
    $env:LIB = $libraries -join ';'
    & $rc /nologo /c65001 /fo (Join-Path $obj 'manager.res') manager.rc
    if ($LASTEXITCODE) { throw "rc failed with $LASTEXITCODE" }
    & (Join-Path $bin 'cl.exe') /nologo /std:c++17 /utf-8 /W4 /O2 /MT /EHsc /permissive- /DUNICODE /D_UNICODE /DWIN32_LEAN_AND_MEAN /DNOMINMAX /D_WIN32_WINNT=0x0A00 /c "/Fo$obj\" $source
    if ($LASTEXITCODE) { throw "cl failed with $LASTEXITCODE" }
    $objects = $source | ForEach-Object { Join-Path $obj ([IO.Path]::ChangeExtension($_, '.obj')) }
    & (Join-Path $bin 'link.exe') /nologo /Brepro /SUBSYSTEM:WINDOWS /MANIFEST:NO /DYNAMICBASE /NXCOMPAT /OPT:REF /OPT:ICF "/OUT:$exe" $objects (Join-Path $obj 'manager.res') user32.lib gdi32.lib shell32.lib advapi32.lib comctl32.lib winhttp.lib ws2_32.lib iphlpapi.lib ole32.lib uuid.lib
    if ($LASTEXITCODE) { throw "link failed with $LASTEXITCODE" }
    Get-FileHash -Algorithm SHA256 $exe
} finally {
    $env:INCLUDE, $env:LIB = $oldInclude, $oldLib
    Pop-Location
}
