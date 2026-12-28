#requires -Version 5.1
# Windows smoke test. The two mock builds are inert text files.
$ErrorActionPreference = 'Stop'
$installer = Join-Path $PSScriptRoot 'Install-History.ps1'
$roaming, $local = $env:APPDATA, $env:LOCALAPPDATA
$tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).Path
$sandbox = Join-Path $tempRoot ('hypersnip-smoke-' + [Guid]::NewGuid().ToString('N'))
[void](New-Item -Path $sandbox -ItemType Directory)

try {
    $env:APPDATA = Join-Path $sandbox 'Roaming'
    $env:LOCALAPPDATA = Join-Path $sandbox 'Local'
    $source = Join-Path $sandbox 'mock build.exe'
    $target = Join-Path $env:LOCALAPPDATA 'Programs\HyperSnipHistory\hypersnip-history.exe'
    $original = Join-Path $env:APPDATA 'hypersnip\settings.toml'
    $settings = Join-Path $env:APPDATA 'HyperSnipHistory\settings.toml'
    $record = Join-Path $env:LOCALAPPDATA 'HyperSnipHistory\history-v1\placeholder'
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($original))
    $previous = @('hotkey = "Ctrl+Shift+7"', 'autosave = true', 'format = "jpeg"', 'start_with_windows = true') -join [Environment]::NewLine
    [IO.File]::WriteAllText($original, $previous)
    [IO.File]::WriteAllText($source, 'mock v1')
    & $installer -Executable $source -NoLaunch -NoShortcut
    if ([IO.File]::ReadAllText($target) -cne 'mock v1') { throw 'First install did not copy the build' }
    if ([IO.File]::ReadAllText($original) -cne $previous) { throw 'First install changed original settings' }
    $seed = [IO.File]::ReadAllLines($settings)
    foreach ($expected in 'hotkey = "Ctrl+Shift+7"', 'autosave = true', 'format = "jpeg"', 'history_enabled = true', 'history_limit = 20', 'start_with_windows = false') {
        if ($seed -cnotcontains $expected) { throw "Missing setting $expected" }
    }

    $edited = @('hotkey = "Alt+Shift+2"', 'history_enabled = true', 'history_limit = 7') -join [Environment]::NewLine
    [IO.File]::WriteAllText($settings, $edited)
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($record))
    [IO.File]::WriteAllText($record, 'keep this record')
    [IO.File]::WriteAllText($source, 'mock v2')
    foreach ($step in 'Upgrade', 'Reinstall') {
        & $installer -Executable $source -NoLaunch -NoShortcut
        if ([IO.File]::ReadAllText($target) -cne 'mock v2') { throw "$step did not install the new build" }
        if ([IO.File]::ReadAllText($original) -cne $previous) { throw "$step changed original settings" }
        if ([IO.File]::ReadAllText($settings) -cne $edited) { throw "$step reset the fork settings" }
        if ([IO.File]::ReadAllText($record) -cne 'keep this record') { throw "$step changed the history" }
    }
    Write-Host 'HyperSnip History install, upgrade and reinstall checks passed.'
} finally {
    $env:APPDATA, $env:LOCALAPPDATA = $roaming, $local
    $folder = Get-Item -LiteralPath $sandbox
    if ($folder.Parent.FullName -eq $tempRoot.TrimEnd('\') -and $folder.Name -match '^hypersnip-smoke-[a-f0-9]{32}$' -and
        -not ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $folder.FullName -Recurse -Force
    }
}
