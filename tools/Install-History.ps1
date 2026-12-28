#requires -Version 5.1
<#
.SYNOPSIS
Install or upgrade the separate HyperSnip History build for the current user.
.DESCRIPTION
First installation enables 20 editable records, including the full desktop
outside the selection. Run only if you want this. An existing History profile
and its records are never replaced. No administrator privileges are needed.
.EXAMPLE
.\tools\Install-History.ps1 -Executable .\target\release\hypersnip.exe
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [string] $Executable,
    [switch] $NoLaunch,
    [switch] $NoShortcut
)
$ErrorActionPreference = 'Stop'

if (-not $Executable) {
    $Executable = Join-Path $PSScriptRoot 'hypersnip-history.exe'
    if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
        $Executable = Join-Path $PSScriptRoot '..\target\release\hypersnip.exe'
    }
}
if (-not (Test-Path -LiteralPath $Executable -PathType Leaf)) {
    throw 'Build this fork with cargo build --release or pass -Executable with the path to the fork build.'
}
$source = (Get-Item -LiteralPath $Executable).FullName
$program = Join-Path $env:LOCALAPPDATA 'Programs\HyperSnipHistory'
$target = Join-Path $program 'hypersnip-history.exe'
$profileDir = Join-Path $env:APPDATA 'HyperSnipHistory'
$settings = Join-Path $profileDir 'settings.toml'
$original = Join-Path $env:APPDATA 'hypersnip\settings.toml'
$first = -not (Test-Path -LiteralPath $settings)

if ($first) {
    Write-Warning 'Editable history will store 20 full-screen records locally, including pixels outside the chosen region and under annotations.'
}
if (-not $PSCmdlet.ShouldProcess($target, 'Install HyperSnip History')) { return }

if ((Get-Process -Name 'hypersnip-history' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $target })) {
    throw 'Finish any edits and exit hypersnip-history.exe before upgrading. If it is resident, use Task Manager after saving your work.'
}

# Stage the complete build next to the installed file. A failed copy or a
# running editor must leave the previous executable intact.
[void][IO.Directory]::CreateDirectory($program)
$staged = Join-Path $program ([IO.Path]::GetRandomFileName())
try {
    [IO.File]::Copy($source, $staged)
    if (Test-Path -LiteralPath $target -PathType Leaf) {
        [IO.File]::Replace($staged, $target, [System.Management.Automation.Language.NullString]::Value)
    } else {
        [IO.File]::Move($staged, $target)
    }
} finally {
    if (Test-Path -LiteralPath $staged -PathType Leaf) { Remove-Item -LiteralPath $staged }
}

if ($first) {
    # HyperSnip writes a flat TOML table. Preserve its strings (including
    # Unicode save paths) verbatim. Startup is a separate opt-in in this app.
    $lines = @()
    if (Test-Path -LiteralPath $original -PathType Leaf) {
        $lines = [IO.File]::ReadAllLines($original) -notmatch '^\s*(history_enabled|history_limit|start_with_windows)\s*='
    }
    if (-not ($lines -match '^\s*hotkey\s*=\s*["'']\s*[^"''\s]')) {
        $lines = @('hotkey = "Alt+Shift+2"') + @($lines -notmatch '^\s*hotkey\s*=')
    }
    $seed = @('history_enabled = true', 'history_limit = 20', 'start_with_windows = false') + @($lines)
    [void][IO.Directory]::CreateDirectory($profileDir)
    $temp = Join-Path $profileDir ([IO.Path]::GetRandomFileName())
    try {
        [IO.File]::WriteAllLines($temp, $seed, [Text.UTF8Encoding]::new($false))
        [IO.File]::Move($temp, $settings)
    } finally {
        if (Test-Path -LiteralPath $temp -PathType Leaf) { Remove-Item -LiteralPath $temp }
    }
}

if (-not $NoShortcut) {
    $menu = [Environment]::GetFolderPath([Environment+SpecialFolder]::Programs)
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut((Join-Path $menu 'HyperSnip History.lnk'))
    $shortcut.TargetPath = $target
    $shortcut.WorkingDirectory = $program
    $shortcut.Arguments = '--settings'
    $shortcut.Save()
}

Write-Host 'Installed HyperSnip History. RustyFiles and its original HyperSnip add-on are unchanged.'
Write-Host 'If the shortcut is taken, go to RustyFiles > Add-ons > HyperSnip > Settings and clear or change its hotkey.'
Write-Host 'Then set Alt+Shift+2 again in HyperSnip History. Enable Start with Windows here if desired.'
if (-not $NoLaunch) {
    Start-Process -FilePath $target -ArgumentList '--settings' -WorkingDirectory $program
}
