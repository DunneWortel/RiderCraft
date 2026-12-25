# Adds a folder to the user's PATH, or removes it. The rest stays as it is, with its %VARIABLES% and its
# registry type. Exits with 3 if there is nothing to add.
param([string] $what, [string] $folder)
$ErrorActionPreference = 'Stop'

# "C:\folder\" on the command line arrives as C:\folder".
$folder = $folder.TrimEnd('\', '"')
if ($folder.Contains(';')) { throw 'PATH has no way to write this folder' }
$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
$path = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
$kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
if ($path -isnot [string]) { throw 'PATH is not text' }

$entry = [regex]::Escape($folder)
$others = $path -replace "^$entry(;|$)|;$entry(?=;|$)"
if ($what -eq 'remove') {
    $new = $others
} elseif ($others -ne $path) {
    exit 3
} else {
    $new = if ($path) { "$path;$folder" } else { $folder }
}

if ($new) { $key.SetValue('Path', $new, $kind) } elseif ($path) { $key.DeleteValue('Path') }
