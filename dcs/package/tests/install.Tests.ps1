# Runs install.ps1 against made-up DCS folders. Needs Pester 5.

BeforeAll {
    $Installer = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
    $Lua = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'lua'
    $Marker = '[minerva-dcs]'

    # Written as code points because Windows PowerShell reads this file as ANSI.
    $Oleg = -join [char[]] (0x41E, 0x43B, 0x435, 0x433)
    $Umlaut = [string] [char] 0xFC

    function Set-Bytes($Path, $Text) {
        [IO.File]::WriteAllBytes($Path, [Text.Encoding]::GetEncoding(28591).GetBytes($Text))
    }

    function Get-Bytes($Path) {
        [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($Path))
    }

    function New-Folder($Path) {
        (New-Item -ItemType Directory -Force -Path $Path).FullName
    }

    $Stock = (Get-Bytes (Join-Path $PSScriptRoot 'MissionScripting.lua')).Replace("`r`n", "`n")

    # A package, a DCS installation and a Saved Games folder of its own per test.
    function New-World($Text = $Stock, $Name = 'world') {
        $root = New-Folder (Join-Path $TestDrive "$([guid]::NewGuid())/$Name")
        $package = New-Folder (Join-Path $root 'package')
        Copy-Item $Installer, (Join-Path $Lua '*.lua') $package
        Copy-Item (Join-Path (Split-Path -Parent $Installer) 'minerva-config.lua') $package
        Set-Bytes (Join-Path $package 'minerva_dcs.dll') 'version 1'
        $dcs = New-Folder (Join-Path $root 'DCS World')
        $null = New-Folder (Join-Path $dcs 'Scripts')
        $saved = New-Folder (Join-Path $root 'Saved Games/DCS')
        $world = [pscustomobject] @{
            Root    = $root
            Package = $package
            Script  = Join-Path $package 'install.ps1'
            Mission = Join-Path $dcs 'Scripts/MissionScripting.lua'
            Backup  = Join-Path $dcs 'Scripts/MissionScripting.lua.before-minerva'
            Minerva = Join-Path $saved 'Scripts/Minerva'
            Hook    = Join-Path $saved 'Scripts/Hooks/minerva-hook.lua'
            Saved   = $saved
            Folders = @{ DcsPath = $dcs; SavedGamesPath = $saved }
        }
        Set-Bytes $world.Mission $Text
        $world
    }

    function Invoke-Installer($World, [hashtable] $Options = @{}) {
        $folders = $World.Folders
        & $World.Script @folders @Options
    }

    function Get-Tree($Path) {
        Get-ChildItem -LiteralPath $Path -Recurse -File |
            ForEach-Object { "$($_.FullName) $((Get-FileHash -LiteralPath $_.FullName).Hash)" } | Sort-Object
    }

    # The text before our line, our line without its ending, and the text after it.
    function Split-AtLine($Text) {
        $found = [regex]::Match($Text, '(?m)^pcall\([^\r\n]*' + [regex]::Escape($Marker) + '[^\r\n]*')
        $found.Success | Should -BeTrue
        [regex]::Matches($Text, [regex]::Escape($Marker)).Count | Should -Be 1
        $Text.Substring(0, $found.Index), $found.Value, $Text.Substring($found.Index + $found.Length)
    }
}

Describe 'install' {
    It 'copies the files and adds the line above the sanitise block' {
        $world = New-World
        Invoke-Installer $world
        foreach ($name in 'minerva_dcs.dll', 'minerva-mission.lua', 'minerva-config.lua') {
            Get-Bytes (Join-Path $world.Minerva $name) | Should -BeExactly (Get-Bytes (Join-Path $world.Package $name))
        }
        Get-Bytes $world.Hook | Should -BeExactly (Get-Bytes (Join-Path $world.Package 'minerva-hook.lua'))
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        $before | Should -Match 'ScriptingSystem'
        $before | Should -Not -Match 'sanitizeModule'
        # Nothing else has changed.
        $before + $after.Substring(1) | Should -BeExactly $Stock
        Get-Bytes $world.Backup | Should -BeExactly $Stock
    }

    It 'adds a line that cannot raise an error' {
        $world = New-World
        Invoke-Installer $world
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        # Everything is inside the function pcall runs, also the call to lfs.
        $line | Should -Match '^pcall\(function\(\) dofile\(lfs\.writedir\(\) \.\. "[\w/.-]+"\) end\) --'
    }

    It 'changes nothing when run again' {
        $world = New-World
        Invoke-Installer $world
        $tree = Get-Tree $world.Root
        Invoke-Installer $world
        Get-Tree $world.Root | Should -Be $tree
    }

    It 'updates the files but keeps the configuration' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes (Join-Path $world.Minerva 'minerva-config.lua') 'listen_address = "0.0.0.0:1"'
        Set-Bytes (Join-Path $world.Package 'minerva_dcs.dll') 'version 2'
        Invoke-Installer $world
        Get-Bytes (Join-Path $world.Minerva 'minerva_dcs.dll') | Should -Be 'version 2'
        Get-Bytes (Join-Path $world.Minerva 'minerva-config.lua') | Should -Be 'listen_address = "0.0.0.0:1"'
    }

    It 'keeps line endings and every other byte' {
        $text = ($Stock + "-- caf$([char] 0xE9) $([char] 0x98)").Replace("`n", "`r`n")
        $world = New-World $text
        Invoke-Installer $world
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        $after | Should -Match '^\r\n'
        $before + $after.Substring(2) | Should -BeExactly $text
    }

    It 'recognises <Shape>' -ForEach @(
        @{ Shape = 'the older form without _G'; Text = "function sanitizeModule(name)`nend`ndo`nsanitizeModule('os')`nrequire = nil`nend`n"; Next = 'function sanitizeModule' }
        @{ Shape = 'modules that were left available by hand'; Text = "local function sanitizeModule(name)`nend`ndo`n`t--sanitizeModule('io')`n`t--sanitizeModule('lfs')`nend`n"; Next = 'local function' }
        @{ Shape = 'a block that is commented out up to require'; Text = "--local function sanitizeModule(name)`n--end`ndo`n--sanitizeModule('os')`nrequire = nil`nloadlib = nil`nend`n"; Next = 'require = nil' }
        @{ Shape = 'a block behind a comment that mentions it'; Text = "--[[`nsanitizeModule('os')`n]]`n_G['require'] = nil`n"; Next = '_G\[' }
        @{ Shape = 'a missing line ending'; Text = "os = nil"; Next = 'os = nil' }
    ) {
        $world = New-World $Text
        Invoke-Installer $world
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        $after | Should -Match "^\n\s*$Next"
        Invoke-Installer $world @{ Uninstall = $true }
        Get-Bytes $world.Mission | Should -BeExactly $Text
    }

    It 'refuses a file without a sanitise block: <Text>' -ForEach @(
        @{ Text = "dofile('Scripts/ScriptingSystem.lua')`n" }
        @{ Text = "--[==[`nsanitizeModule('os')`n]] ]==]`n" }
        @{ Text = "--sanitizeModule('os')`n" }
    ) {
        $world = New-World $Text
        $tree = Get-Tree $world.Root
        { Invoke-Installer $world } | Should -Throw '*unclear where the line for Minerva belongs*'
        Get-Tree $world.Root | Should -Be $tree
    }

    It 'installs again after a DCS update' {
        $world = New-World
        Invoke-Installer $world
        $updated = $Stock + "-- new in this version`n"
        Set-Bytes $world.Mission $updated
        Invoke-Installer $world
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        $before + $after.Substring(1) | Should -BeExactly $updated
        Get-Bytes $world.Backup | Should -BeExactly $updated
    }

    It 'moves a line that ended up below the sanitise block' {
        $world = New-World
        Invoke-Installer $world
        $before, $line, $after = Split-AtLine (Get-Bytes $world.Mission)
        Set-Bytes $world.Mission ($Stock + $line)
        (Invoke-Installer $world @{ Verify = $true })[0] | Should -Match 'wrong place'
        Invoke-Installer $world
        (Split-AtLine (Get-Bytes $world.Mission))[0] | Should -Not -Match 'sanitizeModule'
        Get-Bytes $world.Backup | Should -BeExactly $Stock
    }

    It 'works with the folder name <Name>' -ForEach @(
        @{ Name = 'with spaces' }
        @{ Name = 'Cyrillic' }
        @{ Name = 'umlaut' }
        @{ Name = '[brackets] & $HOME' }
    ) {
        if ($Name -eq 'Cyrillic') { $Name = $Oleg }
        if ($Name -eq 'umlaut') { $Name = "J${Umlaut}rgen" }
        # Creating folders with brackets confuses cmdlets that take wildcards.
        $world = New-World
        $moved = Join-Path (Split-Path -Parent $world.Root) $Name
        [IO.Directory]::Move($world.Root, $moved)
        $dcs = Join-Path $moved 'DCS World'
        $saved = Join-Path $moved 'Saved Games/DCS'
        $script = Join-Path $moved 'package/install.ps1'
        & $script -DcsPath $dcs -SavedGamesPath $saved
        $null = & $script -DcsPath $dcs -SavedGamesPath $saved -Verify
        $LASTEXITCODE | Should -Be 0
        Get-Bytes (Join-Path $saved 'Scripts/Minerva/minerva_dcs.dll') | Should -Be 'version 1'
        # Lua opens files by their ANSI name, so no path may get into the line.
        Get-Bytes (Join-Path $dcs 'Scripts/MissionScripting.lua') | Should -Not -Match '[^\x00-\x7F]'
        & $script -DcsPath $dcs -SavedGamesPath $saved -Uninstall
        Get-Bytes (Join-Path $dcs 'Scripts/MissionScripting.lua') | Should -BeExactly $Stock
    }

    It 'changes nothing if MissionScripting.lua is read-only' {
        $world = New-World
        Set-ItemProperty $world.Mission -Name IsReadOnly -Value $true
        $tree = Get-Tree $world.Root
        try {
            { Invoke-Installer $world } | Should -Throw '*Cannot write to*Nothing was changed*'
            Get-Tree $world.Root | Should -Be $tree
        } finally {
            Set-ItemProperty $world.Mission -Name IsReadOnly -Value $false
        }
    }

    It 'changes nothing while DCS has the module loaded' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes (Join-Path $world.Package 'minerva_dcs.dll') 'version 2'
        Set-Bytes $world.Mission $Stock
        $loaded = [IO.File]::Open((Join-Path $world.Minerva 'minerva_dcs.dll'), 'Open', 'Read', 'Read')
        try {
            { Invoke-Installer $world } | Should -Throw '*Close DCS*'
        } finally {
            $loaded.Dispose()
        }
        Get-Bytes $world.Mission | Should -BeExactly $Stock
    }

    It 'fails before it changes anything if the package is incomplete' {
        $world = New-World
        Remove-Item (Join-Path $world.Package 'minerva_dcs.dll')
        $tree = Get-Tree $world.Root
        { Invoke-Installer $world } | Should -Throw '*Extract the whole package*'
        Get-Tree $world.Root | Should -Be $tree
    }
}

Describe '-WhatIf' {
    It 'changes nothing when installing' {
        $world = New-World
        $tree = Get-Tree $world.Root
        Invoke-Installer $world @{ WhatIf = $true }
        Get-Tree $world.Root | Should -Be $tree
        Test-Path $world.Minerva | Should -BeFalse
    }

    It 'changes nothing when uninstalling' {
        $world = New-World
        Invoke-Installer $world
        $tree = Get-Tree $world.Root
        Invoke-Installer $world @{ Uninstall = $true; WhatIf = $true }
        Get-Tree $world.Root | Should -Be $tree
    }
}

Describe '-Verify' {
    It 'accepts a fresh installation and changes nothing' {
        $world = New-World
        Invoke-Installer $world
        $tree = Get-Tree $world.Root
        Invoke-Installer $world @{ Verify = $true } | Should -Match 'is installed'
        $LASTEXITCODE | Should -Be 0
        Get-Tree $world.Root | Should -Be $tree
    }

    It 'accepts a configuration of your own, or none' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes (Join-Path $world.Minerva 'minerva-config.lua') 'listen_address = "0.0.0.0:1"'
        $null = Invoke-Installer $world @{ Verify = $true }
        $LASTEXITCODE | Should -Be 0
        Remove-Item (Join-Path $world.Minerva 'minerva-config.lua')
        $null = Invoke-Installer $world @{ Verify = $true }
        $LASTEXITCODE | Should -Be 0
    }

    It 'reports that DCS has overwritten the line' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes $world.Mission $Stock
        (Invoke-Installer $world @{ Verify = $true })[0] | Should -Match 'does not load Minerva'
        $LASTEXITCODE | Should -Be 1
    }

    It 'reports files that are missing or from another version' {
        $world = New-World
        Invoke-Installer $world
        Remove-Item $world.Hook
        Set-Bytes (Join-Path $world.Package 'minerva_dcs.dll') 'version 2'
        $report = Invoke-Installer $world @{ Verify = $true }
        $LASTEXITCODE | Should -Be 1
        $report -match 'minerva-hook\.lua is missing' | Should -HaveCount 1
        $report -match 'minerva_dcs\.dll is not the version' | Should -HaveCount 1
    }
}

Describe '-Uninstall' {
    It 'removes exactly what was added' {
        $world = New-World
        $other = Join-Path (New-Folder (Join-Path $world.Saved 'Scripts/Hooks')) 'other-hook.lua'
        Set-Bytes $other 'not ours'
        $tree = Get-Tree $world.Root
        Invoke-Installer $world
        Invoke-Installer $world @{ Uninstall = $true }
        Get-Tree $world.Root | Should -Be $tree
        Test-Path $world.Minerva | Should -BeFalse
    }

    It 'keeps settings, and what others have changed since' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes $world.Mission ((Get-Bytes $world.Mission) + "-- mine`n")
        Set-Bytes (Join-Path $world.Minerva 'minerva-config.lua') 'listen_address = "0.0.0.0:1"'
        Invoke-Installer $world @{ Uninstall = $true }
        Get-Bytes $world.Mission | Should -BeExactly ($Stock + "-- mine`n")
        Get-Bytes $world.Backup | Should -BeExactly $Stock
        Get-ChildItem $world.Minerva | ForEach-Object Name | Should -Be 'minerva-config.lua'
    }

    It 'does nothing if there is nothing to remove' {
        $world = New-World
        $tree = Get-Tree $world.Root
        Invoke-Installer $world @{ Uninstall = $true }
        Get-Tree $world.Root | Should -Be $tree
    }

    It 'works after a DCS update has removed the line' {
        $world = New-World
        Invoke-Installer $world
        Set-Bytes $world.Mission $Stock
        Invoke-Installer $world @{ Uninstall = $true }
        Get-Bytes $world.Mission | Should -BeExactly $Stock
        Test-Path $world.Backup | Should -BeFalse
        Test-Path $world.Hook | Should -BeFalse
    }

    It 'cannot be combined with -Verify' {
        $world = New-World
        { Invoke-Installer $world @{ Uninstall = $true; Verify = $true } } | Should -Throw
    }
}

Describe 'finding the folders' {
    BeforeEach {
        $old = $env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:USERPROFILE
        $world = New-World
        $env:ProgramFiles = Join-Path $world.Root 'Program Files'
        ${env:ProgramFiles(x86)} = ''
        $env:USERPROFILE = $world.Root

        function Add-Dcs($Name) {
            $dcs = New-Folder (Join-Path $env:ProgramFiles "Eagle Dynamics/$Name")
            $null = New-Folder (Join-Path $dcs 'Scripts')
            Set-Bytes (Join-Path $dcs 'Scripts/MissionScripting.lua') $Stock
        }
    }

    AfterEach {
        $env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:USERPROFILE = $old
    }

    It 'finds the only installation' {
        Add-Dcs 'DCS World'
        & $world.Script
        $path = Join-Path $env:ProgramFiles 'Eagle Dynamics/DCS World/Scripts/MissionScripting.lua'
        $null = Split-AtLine (Get-Bytes $path)
        Test-Path $world.Hook | Should -BeTrue
    }

    It 'asks which one if there are several' {
        Add-Dcs 'DCS World'
        Add-Dcs 'DCS World Server'
        { & $world.Script } | Should -Throw '*Choose one with -DcsPath:*DCS World Server*'
        $null = New-Folder (Join-Path $world.Root 'Saved Games/DCS.server')
        $dcs = $world.Folders.DcsPath
        { & $world.Script -DcsPath $dcs } | Should -Throw '*Choose one with -SavedGamesPath:*DCS.server*'
    }

    It 'says so if there is none' {
        { & $world.Script } | Should -Throw '*Give its path with -DcsPath*'
        $dcs = $world.Folders.DcsPath
        Remove-Item -Recurse (Join-Path $world.Root 'Saved Games')
        { & $world.Script -DcsPath $dcs } | Should -Throw '*Give its path with -SavedGamesPath*'
    }

    It 'rejects a path that is not a DCS installation' {
        { & $world.Script -DcsPath $world.Root } | Should -Throw '*is not a DCS installation*'
    }
}
