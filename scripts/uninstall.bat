@echo off
setlocal DisableDelayedExpansion
chcp 65001 >nul
set "MOD_SCRIPT=%~f0"
powershell.exe -NoLogo -NoProfile -Command "try { $body=[IO.File]::ReadAllText($env:MOD_SCRIPT); & ([scriptblock]::Create($body.Substring($body.LastIndexOf('# PowerShell payload')))) } catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }"
set "rc=%errorlevel%"
pause
exit /b %rc%
# PowerShell payload
$ErrorActionPreference = 'Stop'
$kit = Split-Path -LiteralPath $env:MOD_SCRIPT
$name = 'vodka-0.9.2-xbox-triggers.exe'
$expected = '52A28F8B1A958A4F706EA22A78A4244510A84D2BB16332B15D406A69B3E7CF5C'
function Test-VodkaFolder($folder) {
    $folder -and (Test-Path -LiteralPath (Join-Path $folder 'vodka.exe') -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $folder 'launcher-config.json') -PathType Leaf)
}
$root = $PWD.Path
if (!(Test-VodkaFolder $root)) {
    $root = $null
    $link = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'VODKA.lnk'
    if (Test-Path -LiteralPath $link) {
        try {
            $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
            $root = Split-Path -LiteralPath $shortcut.TargetPath
            if (!(Test-VodkaFolder $root)) { $root = $shortcut.WorkingDirectory }
        } catch { $root = $null }
    }
}
if (!(Test-VodkaFolder $root)) {
    $root = (Read-Host 'Enter the full Vodka 0.9.2 directory path').Trim().Trim('"')
    if (!(Test-VodkaFolder $root)) { throw 'Cannot find vodka.exe and launcher-config.json.' }
}
$root = (Get-Item -LiteralPath $root).FullName
Write-Host "Vodka directory: $root"
if (Get-Process -Name vodka,vodka-launcher,game_scarlett,vodka-0.9.2-xbox-triggers -ErrorAction SilentlyContinue) {
    throw 'Close Vodka, the launcher and the game first.'
}
$base = Join-Path $root 'vodka.exe'
$mod = Join-Path $root $name
$config = Join-Path $root 'launcher-config.json'
$backups = Join-Path $root 'backups'
$utf8 = [Text.UTF8Encoding]::new($false)
$cfg = [IO.File]::ReadAllText($config) | ConvertFrom-Json
function Save-LauncherPath($exe) {
    $cfg.paths.larpExe = $exe
    $json = $cfg | ConvertTo-Json -Depth 20
    if (($json | ConvertFrom-Json).paths.larpExe -ne $exe) { throw 'Cannot update launcher path.' }
    [IO.File]::WriteAllText($tmp, $json, $utf8)
    [IO.File]::Replace($tmp, $config, "$tmp.old")
}
$tmp = "$config.$([guid]::NewGuid()).tmp"
function Get-Sha256($path) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $stream = [IO.File]::OpenRead($path)
        try { return [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '') }
        finally { $stream.Dispose() }
    } finally { $sha.Dispose() }
}
$exists = Test-Path -LiteralPath $mod -PathType Leaf
if ($exists -and (Get-Sha256 $mod) -ne $expected) { throw 'Unexpected mod file. Refusing to delete it.' }
if ([IO.Path]::GetFileName($cfg.paths.larpExe) -eq $name) {
    $backup = Get-ChildItem -LiteralPath $backups -Filter 'launcher-config.json.bak_*' -File -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    try {
        if ($backup) {
            $saved = [IO.File]::ReadAllText($backup.FullName) | ConvertFrom-Json
            if (!$saved.paths.larpExe -or [IO.Path]::GetFileName($saved.paths.larpExe) -eq $name) { throw 'Invalid backup.' }
            [IO.File]::Copy($backup.FullName, $tmp)
            [IO.File]::Replace($tmp, $config, "$tmp.old")
        } else {
            Save-LauncherPath $base
        }
    } finally {
        Remove-Item -LiteralPath $tmp,"$tmp.old" -Force -ErrorAction SilentlyContinue
    }
}
if ($exists) { Remove-Item -LiteralPath $mod -Force }
Write-Host 'Uninstalled. Original vodka.exe and configuration backups preserved.'
