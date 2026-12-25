#Requires -Version 7
# Makes target\RiderCraft-<version>-setup.exe.
param(
    [string] $makensis, # where makensis.exe is, if not on the PATH or where NSIS installs itself
    [switch] $noBuild   # pack the program that is there already
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location "$PSScriptRoot\.."

if (!$makensis) {
    $makensis = (Get-Command makensis -ErrorAction Ignore).Source ?? "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
}
if (!(Test-Path $makensis)) { throw 'NSIS 3 is needed: https://nsis.sourceforge.io' }

# The program needs this library, which Windows doesn't have. It comes with the C++ tools that Rust uses.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vcruntime = & $vswhere -latest -products * -find 'VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140.dll' |
    Select-Object -Last 1
if (!$vcruntime) { throw 'vcruntime140.dll was not found in Visual Studio or its build tools' }

if (!$noBuild) { cargo build --release --locked }

# The licences of all that is in the program: its crates with the C code in them, the fonts and the icons.
$target = 'x86_64-pc-windows-msvc'
$used = cargo tree --locked --edges normal --target $target --prefix none --format '{p}' |
    ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
$packages = (cargo metadata --locked --format-version 1 --filter-platform $target | ConvertFrom-Json).packages |
    Where-Object { $_.name -notlike 'ridercraft*' -and "$($_.name) v$($_.version)" -in $used }
function Find-Licence($folder, $of) {
    Get-ChildItem $folder -Recurse -File |
        Where-Object Name -Match '^(licen[sc]e|copying|copyright|notice|unlicense|ofl|ftl)([-_.](?!(rs|c|h|py|js|json|toml|html)$).*)?$' |
        ForEach-Object { @{ of = $of; text = (Get-Content $_ -Raw).Trim() -replace '\r\n', "`n" } }
}
$texts = @(
    Find-Licence assets\fonts 'Fonts: Inter and JetBrains Mono'
    Find-Licence assets\icons 'Icons of IntelliJ IDEA Community Edition'
    foreach ($package in $packages) {
        $of = "$($package.name) $($package.version)"
        $found = Find-Licence (Split-Path $package.manifest_path) $of
        # Some crates only name their licence.
        $found ?? @{ of = $of; text = "$($package.license)`n$($package.authors -join ', ')`n$($package.repository)" }
    }
)
$line = '-' * 80
@(
    'RiderCraft contains the software below.'
    'Portions of this software are copyright (c) The FreeType Project (https://freetype.org). All rights reserved.'
    $texts | Group-Object { $_.text } | ForEach-Object {
        "`n$line`n$(($_.Group.of | Select-Object -Unique) -join ', ')`n$line`n`n$($_.Name)"
    }
) | Set-Content target\THIRD-PARTY.txt -Encoding utf8BOM

& $makensis /V2 "/DVCRUNTIME=$vcruntime" installer\ridercraft.nsi
Get-Item target\RiderCraft-*-setup.exe
