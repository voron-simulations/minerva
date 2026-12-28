<#
.SYNOPSIS
Installs the Minerva adapter for DCS World.

.DESCRIPTION
Copies the adapter to the DCS folder in Saved Games, and adds one line to
Scripts\MissionScripting.lua in the folder DCS is installed in, above the part that takes
os, io and lfs away from missions. That part is left as it is.

DCS updates overwrite MissionScripting.lua. Run this script again after each of them.

.PARAMETER DcsPath
The folder DCS is installed in. Found by itself if there is only one.

.PARAMETER SavedGamesPath
The folder DCS keeps its settings and logs in, e.g. "C:\Users\me\Saved Games\DCS". Found by
itself if there is only one.

.PARAMETER Verify
Changes nothing, only checks the installation. The exit code is 1 if something is missing.

.PARAMETER Uninstall
Removes what the installation added.

.EXAMPLE
.\install.ps1

.EXAMPLE
.\install.ps1 -Verify

.EXAMPLE
.\install.ps1 -DcsPath "D:\DCS World Server" -SavedGamesPath "$HOME\Saved Games\DCS.server"
#>
[CmdletBinding(SupportsShouldProcess = $true, DefaultParameterSetName = 'Install')]
param(
    [string] $DcsPath,
    [string] $SavedGamesPath,

    [Parameter(ParameterSetName = 'Verify', Mandatory = $true)]
    [switch] $Verify,

    [Parameter(ParameterSetName = 'Uninstall', Mandatory = $true)]
    [switch] $Uninstall
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# The closure keeps every possible error inside the pcall, also one from lfs.writedir(): an
# error would stop MissionScripting.lua before it takes os, io and lfs away from missions.
# Asking DCS for the folder keeps user names out of the line, whatever their characters.
$Marker = '-- [minerva-dcs] added by install.ps1'
$Line = 'pcall(function() dofile(lfs.writedir() .. "Scripts/Minerva/minerva-mission.lua") end) ' + $Marker

# Maps every byte to one character and back, so that what we do not touch in
# MissionScripting.lua stays the same whatever its encoding is.
$Bytes = [Text.Encoding]::GetEncoding(28591)

function Join-Paths([string] $Base, [string[]] $Parts) {
    foreach ($part in $Parts) { $Base = Join-Path $Base $part }
    $Base
}

# Finding the folders -----------------------------------------------------------------------

function Get-MissionScripting([string] $Dcs) {
    Join-Paths $Dcs 'Scripts', 'MissionScripting.lua'
}

function Find-Dcs {
    foreach ($product in 'DCS World', 'DCS World OpenBeta', 'DCS World Server', 'DCS World OpenBeta Server') {
        $key = "HKCU:\Software\Eagle Dynamics\$product"
        $entry = Get-ItemProperty -LiteralPath $key -Name Path -ErrorAction SilentlyContinue
        if ($entry) { $entry.Path }
        if ($env:ProgramFiles) { Join-Paths $env:ProgramFiles 'Eagle Dynamics', $product }
    }
    if (${env:ProgramFiles(x86)}) {
        Join-Paths ${env:ProgramFiles(x86)} 'Steam', 'steamapps', 'common', 'DCSWorld'
    }
}

function Find-SavedGames {
    foreach ($variant in 'DCS', 'DCS.openbeta', 'DCS.server') {
        Join-Paths $env:USERPROFILE 'Saved Games', $variant
    }
}

# Returns the one folder to use, or explains why there is none.
function Select-Folder([string] $Given, [scriptblock] $Find, [scriptblock] $Test, [string] $Parameter, [string] $What) {
    if ($Given) {
        if (-not (& $Test $Given)) { throw "$Given is not $What." }
        return (Convert-Path -LiteralPath $Given)
    }
    $found = @(& $Find | Where-Object { $_ -and (& $Test $_) } |
            ForEach-Object { (Convert-Path -LiteralPath $_).TrimEnd('\', '/') } | Sort-Object -Unique)
    if ($found.Count -eq 0) { throw "Could not find $What. Give its path with -$Parameter." }
    if ($found.Count -gt 1) {
        throw "There is more than one folder that is $What. Choose one with -${Parameter}: $($found -join ', ')"
    }
    $found[0]
}

# MissionScripting.lua ----------------------------------------------------------------------

function Remove-Line([string] $Text) {
    [regex]::Replace($Text, '(?m)^pcall\([^\r\n]*' + [regex]::Escape($Marker) + '[^\r\n]*(\r\n|\n|\z)', '')
}

function Add-Line([string] $Text) {
    # Blanks out block comments, as a line inside one would never run.
    $code = [regex]::Replace($Text, '(?s)--\[(=*)\[.*?(\]\1\]|\z)', {
            param($comment) $comment.Value -replace '[^\r\n]', ' '
        })
    $sanitise = [regex]::Match($code,
        '(?m)^[ \t]*((local[ \t]+)?function[ \t]+sanitizeModule\b|sanitizeModule[ \t]*\(|' +
        '(_G\[[''"])?(os|io|lfs|require|loadlib|package)([''"]\])?[ \t]*=[ \t]*nil\b)')
    if (-not $sanitise.Success) {
        throw 'MissionScripting.lua does not have the part that takes os, io and lfs away from missions, ' +
        'so it is unclear where the line for Minerva belongs. Repair DCS to get the original file back, ' +
        "or add this line yourself, before anything that removes require, lfs or os:`n$Line"
    }
    $ending = if ($Text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $Text.Insert($sanitise.Index, $Line + $ending)
}

function Read-Script([string] $Path) {
    $Bytes.GetString([IO.File]::ReadAllBytes($Path))
}

# Fails before anything has been changed, rather than halfway through.
function Assert-Writable([string] $Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    try {
        [IO.File]::Open($Path, 'Open', 'ReadWrite', 'None').Dispose()
    } catch {
        throw "Cannot write to ${Path}. Close DCS, make sure that the file is not read-only, and if DCS " +
        "is in a protected folder run this as administrator. Nothing was changed. ($($_.Exception.GetBaseException().Message))"
    }
}

# The three things this script does ---------------------------------------------------------

function Test-SameFile([string] $One, [string] $Other) {
    (Test-Path -LiteralPath $Other) -and
    (Get-FileHash -LiteralPath $One).Hash -eq (Get-FileHash -LiteralPath $Other).Hash
}

function Install-Minerva {
    $text = Read-Script $MissionScripting
    # Also moves a line that has ended up in the wrong place.
    $wanted = Add-Line (Remove-Line $text)
    Assert-Writable $MissionScripting
    $Files | ForEach-Object { Assert-Writable $_.Target }

    foreach ($file in $Files) {
        $keep = $file.IsConfig -and (Test-Path -LiteralPath $file.Target)
        if ($keep -or (Test-SameFile $file.Source $file.Target)) { continue }
        if ($PSCmdlet.ShouldProcess($file.Target, 'Copy file')) {
            [void] [IO.Directory]::CreateDirectory((Split-Path -Parent $file.Target))
            [IO.File]::Copy($file.Source, $file.Target, $true)
        }
    }

    # Last, so that the line never refers to a file that is not there yet.
    if ($wanted -cne $text -and $PSCmdlet.ShouldProcess($MissionScripting, 'Add the line that loads Minerva')) {
        # Without our line, this is the file as DCS or the user last left it.
        if ((Remove-Line $text) -ceq $text) { [IO.File]::Copy($MissionScripting, $Backup, $true) }
        [IO.File]::WriteAllBytes($MissionScripting, $Bytes.GetBytes($wanted))
    }
    if (-not $WhatIfPreference) {
        'Installed. DCS updates undo the change to MissionScripting.lua: run this again after each of them.'
    }
}

function Test-Minerva {
    $problems = @(
        $text = Read-Script $MissionScripting
        if ((Remove-Line $text) -ceq $text) {
            "$MissionScripting does not load Minerva. A DCS update may have overwritten it."
        } elseif ((Add-Line (Remove-Line $text)) -cne $text) {
            "$MissionScripting has the line that loads Minerva in the wrong place, or changed."
        }
        foreach ($file in $Files) {
            if (-not (Test-Path -LiteralPath $file.Target)) {
                # Optional: the adapter has defaults.
                if (-not $file.IsConfig) { "$($file.Target) is missing." }
            } elseif (-not $file.IsConfig -and -not (Test-SameFile $file.Source $file.Target)) {
                "$($file.Target) is not the version in this package."
            }
        }
    )
    if ($problems) {
        $problems
        'Run install.ps1 to repair this.'
    } else {
        "Minerva is installed in $MissionScripting and $SavedGames."
    }
    $script:Healthy = -not $problems
}

function Uninstall-Minerva {
    $text = Read-Script $MissionScripting
    $wanted = Remove-Line $text
    if ($wanted -cne $text) { Assert-Writable $MissionScripting }
    $Files | ForEach-Object { Assert-Writable $_.Target }

    if ($wanted -cne $text -and $PSCmdlet.ShouldProcess($MissionScripting, 'Remove the line that loads Minerva')) {
        [IO.File]::WriteAllBytes($MissionScripting, $Bytes.GetBytes($wanted))
    }
    if (Test-Path -LiteralPath $Backup) {
        if ((Read-Script $Backup) -ceq $wanted) {
            Remove-Item -LiteralPath $Backup
        } else {
            "Kept $Backup, as MissionScripting.lua has changed since."
        }
    }
    foreach ($file in $Files | Where-Object { Test-Path -LiteralPath $_.Target }) {
        if ($file.IsConfig -and -not (Test-SameFile $file.Source $file.Target)) {
            "Kept $($file.Target), as it has your settings."
        } else {
            Remove-Item -LiteralPath $file.Target
        }
    }
    if ((Test-Path -LiteralPath $Folder) -and -not (Get-ChildItem -LiteralPath $Folder -Force)) {
        Remove-Item -LiteralPath $Folder
    }
    if (-not $WhatIfPreference) { 'Uninstalled.' }
}

# -------------------------------------------------------------------------------------------

$dcs = Select-Folder $DcsPath { Find-Dcs } { param($path) Test-Path -LiteralPath (Get-MissionScripting $path) } `
    'DcsPath' 'a DCS installation, a folder with Scripts\MissionScripting.lua'
$SavedGames = Select-Folder $SavedGamesPath { Find-SavedGames } { param($path) Test-Path -LiteralPath $path -PathType Container } `
    'SavedGamesPath' 'the folder of DCS in Saved Games, which DCS creates when it first starts'

$MissionScripting = Get-MissionScripting $dcs
$Backup = "$MissionScripting.before-minerva"
$Folder = Join-Paths $SavedGames 'Scripts', 'Minerva'
$Files = foreach ($name in 'minerva_dcs.dll', 'minerva-mission.lua', 'minerva-config.lua', 'minerva-hook.lua') {
    $source = Join-Path $PSScriptRoot $name
    if (-not (Test-Path -LiteralPath $source)) { throw "$source is missing. Extract the whole package first." }
    $target = if ($name -eq 'minerva-hook.lua') { Join-Paths $SavedGames 'Scripts', 'Hooks' } else { $Folder }
    [pscustomobject] @{
        Source   = $source
        Target   = Join-Path $target $name
        IsConfig = $name -eq 'minerva-config.lua'
    }
}

switch ($PSCmdlet.ParameterSetName) {
    'Install' { Install-Minerva }
    'Uninstall' { Uninstall-Minerva }
    'Verify' {
        Test-Minerva
        exit [int] (-not $Healthy)
    }
}
