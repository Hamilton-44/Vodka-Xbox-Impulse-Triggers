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
if ((Get-Sha256 $base) -ne '286FD48DE30C2EE1638CFD88CF37002E3E44A0B69317090CFB2F46845283426D') {
    throw 'Version mismatch. Original Vodka 0.9.2 required (SHA-256 mismatch).'
}
if ((Test-Path -LiteralPath $mod) -or [IO.Path]::GetFileName($cfg.paths.larpExe) -eq $name) {
    throw 'Mod already present. Uninstall first.'
}
$delta = Join-Path $kit 'xbox-triggers-0.9.2.vcdiff'
$tool = Join-Path $kit 'xdelta3.exe'
if ((Get-Sha256 $tool) -ne '164F7BEA9C480FCA5613F0016F545304210E7E99203FEDD965849306CCB862E6') { throw 'Unexpected xdelta3.exe.' }
[void][IO.Directory]::CreateDirectory($backups)
$backup = Join-Path $backups ("launcher-config.json.bak_" + (Get-Date -Format 'yyyyMMdd_HHmmss_fff'))
[IO.File]::Copy($config, $backup)
try {
    & $tool -d -f -s $base $delta $mod
    if ($LASTEXITCODE -ne 0) { throw 'Patch failed. Extract the complete release ZIP and try again.' }
    if ((Get-Sha256 $mod) -ne $expected) { throw 'Patched SHA-256 mismatch.' }
    Save-LauncherPath $mod
} catch {
    if (Test-Path -LiteralPath $mod) { Remove-Item -LiteralPath $mod -Force }
    throw
} finally {
    Remove-Item -LiteralPath $tmp,"$tmp.old" -Force -ErrorAction SilentlyContinue
}
Write-Host "Installed. Backup: $backup"
