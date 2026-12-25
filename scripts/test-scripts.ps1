# Tests for the PowerShell parts of a release. They build nothing, download nothing and work
# in a folder of their own: pwsh -NoProfile -File scripts\test-scripts.ps1
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "release-parts.ps1")
. (Join-Path $PSScriptRoot "ffmpeg-checks.ps1")

$script:failed = 0
$testRoot = Join-Path ([System.IO.Path]::GetTempPath()) "lumaclip-scripts-$PID"
# On GitHub some answers are other ones; the tests ask for both.
$onGitHub = $env:GITHUB_ACTIONS
$env:GITHUB_ACTIONS = ""

function Test-That {
    param([string]$What, [scriptblock]$Body)
    $dir = Join-Path $testRoot ($What -replace '[^a-z]+', '-')
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    try {
        & $Body $dir
        Write-Host "ok      $What"
    } catch {
        $script:failed++
        Write-Host "FAILED  $What`n        $_`n        $($_.InvocationInfo.PositionMessage)"
    }
}

function Assert-Equal {
    param($Actual, $Expected)
    if ("$Actual" -cne "$Expected") { throw "Expected '$Expected', got '$Actual'." }
}

function Assert-Fails {
    param([string]$Like, [scriptblock]$Body)
    try { & $Body | Out-Null } catch {
        if ("$_" -like $Like) { return }
        throw "Failed with '$_', not with '$Like'."
    }
    throw "Did not fail with '$Like'."
}

function Get-Text { param([string]$Path) return [System.IO.File]::ReadAllText($Path) }

function New-TestRepo {
    param([string]$Dir)
    $ErrorActionPreference = "Continue"
    git init --quiet $Dir
    git -C $Dir config core.autocrlf true
    Set-Content -Path (Join-Path $Dir "a.txt") -Value "a"
    git -C $Dir add a.txt 2>$null
    git -C $Dir -c user.name=test -c user.email=test@example.com -c commit.gpgsign=false commit --quiet -m "a" 2>$null
}

try {
    Test-That "the version is the same in all files of this repository" {
        Assert-Equal ((Get-ReleaseVersion (Split-Path -Parent $PSScriptRoot)) -match '^\d+\.\d+\.\d+$') $true
    }

    Test-That "a file with another version or another tag stops the release" {
        param($dir)
        $files = [ordered]@{
            "Cargo.toml" = "[workspace.package]`r`nversion = ""2.0.0""`r`n[workspace.dependencies]`r`nx = { version = ""1"" }`r`n"
            "apps/lumaclip-studio/src-tauri/Cargo.toml" = "[package]`nname = ""x""`nversion = ""2.0.0""`n"
            "apps/lumaclip-studio/src-tauri/tauri.conf.json" = "{`n  ""version"": ""2.0.0""`n}"
            "apps/lumaclip-studio/package.json" = "{`n  ""name"": ""x"",`n  ""version"": ""2.0.0""`n}"
            "apps/lumaclip-studio/package-lock.json" = "{`n  ""name"": ""x"",`n  ""version"": ""2.0.0"",`n  ""lockfileVersion"": 3`n}"
            "docs/index.html" = "<a>Download v2.0.0</a>"
        }
        foreach ($name in $files.Keys) {
            $path = Join-Path $dir $name
            New-Item -ItemType Directory -Force -Path (Split-Path -Parent $path) | Out-Null
            Write-TextFile $path $files[$name]
        }
        Assert-Equal (Get-ReleaseVersion $dir) "2.0.0"
        Assert-Equal (Get-ReleaseVersion $dir @("v2.0.0", "v-latest")) "2.0.0"
        Assert-Fails "*has the tag v2.0.1, but*2.0.0*" { Get-ReleaseVersion $dir @("v2.0.1") }
        Write-TextFile (Join-Path $dir "docs/index.html") "<a>Download v2.0.0</a> LumaClipSetup.exe (v1.2.1)"
        Assert-Fails "*not the same everywhere*docs/index.html says 2.0.0 and 1.2.1*" { Get-ReleaseVersion $dir }
    }

    Test-That "a commit is only fit for a release when it is on GitHub and nothing was changed" {
        param($dir)
        $repo = Join-Path $dir "repo"
        New-TestRepo $repo
        $state = Get-CommitState $repo
        Assert-Equal ($state.Problems -join "|") "the commit is not on GitHub yet"
        Assert-Equal ($state.Commit -match '^[0-9a-f]{7,}$') $true
        Assert-Equal ($state.Day -match '^\d{4}-\d\d-\d\d$') $true

        git -C $repo update-ref refs/remotes/origin/main HEAD
        git -C $repo tag v2.0.0
        New-Item -ItemType Directory -Path (Join-Path $repo "crates") | Out-Null
        Set-Content -Path (Join-Path $repo "notes.md") -Value "mine"
        $state = Get-CommitState $repo
        Assert-Equal $state.Problems.Count 0
        Assert-Equal ($state.Tags -join "|") "v2.0.0"

        # Written again with other line ends, as builds do with generated files. The content that
        # git keeps is the same.
        Write-TextFile (Join-Path $repo "a.txt") "a"
        Assert-Equal (Get-CommitState $repo).Problems.Count 0

        Set-Content -Path (Join-Path $repo "a.txt") -Value "b"
        Set-Content -Path (Join-Path $repo "crates\new.rs") -Value "x"
        $state = Get-CommitState $repo
        Assert-Equal ($state.Problems -join "|") "there are changes that are not committed (a.txt, crates/new.rs)"
        Assert-Equal $state.Commit.EndsWith("+") $true
    }

    Test-That "a folder without git is told so" {
        param($dir)
        # Or git would find the repository that the temp folder happens to be in.
        $env:GIT_CEILING_DIRECTORIES = $testRoot
        try { Assert-Fails "*is not a git repository*" { Get-CommitState $dir } } finally { $env:GIT_CEILING_DIRECTORIES = $null }
    }

    Test-That "a program that names a folder of the PC it was built on is found" {
        param($dir)
        $folder = "C:\Users\J$([char]0xFC)rgen"
        $program = Join-Path $dir "x.exe"
        foreach ($encoding in @([System.Text.Encoding]::UTF8, [System.Text.Encoding]::Unicode)) {
            [System.IO.File]::WriteAllBytes($program, [byte[]](0, 255) + $encoding.GetBytes("c:\users\J$([char]0xFC)rgen\.cargo\x.rs") + [byte[]](7))
            Assert-Equal (Test-NamesFolder $program $folder) $true
        }
        [System.IO.File]::WriteAllBytes($program, [byte[]](0, 255) + [System.Text.Encoding]::UTF8.GetBytes("cargo\x.rs"))
        Assert-Equal (Test-NamesFolder $program $folder) $false
    }

    Test-That "a setup holds what was built, and the texts describe it" {
        param($dir)
        $program = Join-Path $dir "stub.exe"
        Write-TextFile $program "the program"
        Write-TextFile (Join-Path $dir "LumaClip.exe") ("MZ" + "x" * 5000)
        Write-TextFile (Join-Path $dir "LUMACLIP-LICENSE.txt") "MIT"
        Write-TextFile (Join-Path $dir "LumaClipUninstaller.exe") "the program"
        $state = [pscustomobject]@{ Commit = "abc1234"; Day = "2026-12-25"; Problems = @() }
        $files = @("LumaClip.exe", "LUMACLIP-LICENSE.txt")
        Write-BuildInfo $dir (New-BuildInfo "2.0.0" $state $files ([ordered]@{ rustc = "rustc 1" }))

        $setup = New-Setup $dir $program
        Assert-Equal (Split-Path -Leaf $setup) "LumaClipSetup.exe"
        $bytes = [System.IO.File]::ReadAllBytes($setup)
        $stub = [BitConverter]::ToUInt64($bytes, $bytes.Length - 24)
        $zip = [BitConverter]::ToUInt64($bytes, $bytes.Length - 16)
        Assert-Equal $stub (Get-Item $program).Length
        Assert-Equal ($stub + $zip + 24) $bytes.Length
        Assert-Equal ([System.Text.Encoding]::ASCII.GetString($bytes, $bytes.Length - 8, 8)) "LUMAPKG1"
        $archive = New-Object System.IO.Compression.ZipArchive((New-Object System.IO.MemoryStream(, [byte[]]$bytes[$stub..($stub + $zip - 1)])))
        Assert-Equal (@($archive.Entries | ForEach-Object { $_.FullName }) -join "|") ($files -join "|")

        Write-ReleaseTexts $dir
        $hash = (Get-FileHash $setup).Hash
        Assert-Equal (Get-Text (Join-Path $dir "SHA256SUMS.txt")) "$($hash.ToLowerInvariant())  LumaClipSetup.exe`n"
        $notes = Get-Text (Join-Path $dir "release-notes.md")
        foreach ($part in @("is not signed", "More info", $hash, "Get-FileHash .\LumaClipSetup.exe")) {
            Assert-Equal $notes.Contains($part) $true
        }
        Assert-Equal $notes.Contains("built on GitHub") $false
        $info = Read-BuildInfo $dir
        Assert-Equal "$($info.version) $($info.commit) $($info.date) $($info.tools.rustc) $($info.signed)" "2.0.0 abc1234 2026-12-25 rustc 1 False"
        Assert-Equal $info.sha256.'LumaClipSetup.exe' $hash.ToLowerInvariant()
        Assert-Equal $info.sha256.'LumaClip.exe' (Get-FileHash (Join-Path $dir "LumaClip.exe")).Hash.ToLowerInvariant()
        Assert-Equal @(Get-ChildItem $dir -Include *.tmp, *.zip -Recurse).Count 0
    }

    Test-That "a build for development cannot be taken for a release" {
        param($dir)
        $program = Join-Path $dir "stub.exe"
        Write-TextFile $program "the program"
        Write-TextFile (Join-Path $dir "LumaClip.exe") "MZ"
        Write-TextFile (Join-Path $dir "LumaClipUninstaller.exe") "the program"
        $state = [pscustomobject]@{ Commit = "abc1234+"; Day = "2026-12-25"; Problems = @("the commit is not on GitHub yet") }
        Write-BuildInfo $dir (New-BuildInfo "2.0.0" $state @("LumaClip.exe") @{} (@("made with -NoFfmpeg") + $state.Problems))
        Assert-Equal (Split-Path -Leaf (New-Setup $dir $program)) "LumaClipSetup-dev.exe"
        Assert-Equal ((Read-BuildInfo $dir).notARelease -join "|") "made with -NoFfmpeg|the commit is not on GitHub yet"
    }

    Test-That "a signed setup brings its signed uninstaller, and the texts say who built it" {
        param($dir)
        function Test-Signed { return $true }
        $program = Join-Path $dir "stub.exe"
        Write-TextFile $program "the program"
        Write-TextFile (Join-Path $dir "LumaClip.exe") "MZ"
        Write-TextFile (Join-Path $dir "LumaClipUninstaller.exe") "signed"
        $env:GITHUB_ACTIONS = "true"
        $before = $env:GITHUB_REPOSITORY
        $env:GITHUB_REPOSITORY = "someone/something"
        try {
            Write-BuildInfo $dir (New-BuildInfo "2.0.0" ([pscustomobject]@{ Commit = "abc1234"; Day = "2026-12-25" }) @("LumaClip.exe") @{})
            $setup = New-Setup $dir $program
            Write-ReleaseTexts $dir
        } finally {
            $env:GITHUB_ACTIONS = ""
            $env:GITHUB_REPOSITORY = $before
        }
        Assert-Equal ([System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($setup)).Contains("LumaClipUninstaller.exe")) $true
        $notes = Get-Text (Join-Path $dir "release-notes.md")
        Assert-Equal $notes.Contains("is signed") $true
        Assert-Equal $notes.Contains("built on GitHub from commit abc1234") $true
        Assert-Equal $notes.Contains("--repo someone/something") $true
    }

    Test-That "the FFmpeg that is unpacked is the pinned one or none" {
        param($dir)
        # There is no FFmpeg here that could be asked for its version.
        function Get-FfmpegBuildIdentity {
            param([string]$BinDir)
            $files = [ordered]@{}
            foreach ($file in Get-ChildItem $BinDir) { $files[$file.Name] = (Get-FileHash $file.FullName).Hash.ToLowerInvariant() }
            return [ordered]@{ version = "ffmpeg version 1"; files = $files }
        }
        $source = Join-Path $dir "source"
        New-Item -ItemType Directory -Path (Join-Path $source "ffmpeg-1\bin") | Out-Null
        Write-TextFile (Join-Path $source "ffmpeg-1\LICENSE") "GPL"
        Write-TextFile (Join-Path $source "ffmpeg-1\bin\ffmpeg.exe") "ffmpeg"
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = Join-Path $dir "ffmpeg.zip"
        [System.IO.Compression.ZipFile]::CreateFromDirectory($source, $archive)
        $identity = Get-FfmpegBuildIdentity (Join-Path $source "ffmpeg-1\bin")

        $pinFile = Join-Path $dir "pin.json"
        Assert-Equal (Write-FfmpegPin $identity $pinFile) $false
        $pin = Get-Content -Raw $pinFile | ConvertFrom-Json
        $pin | Add-Member -NotePropertyName archive -NotePropertyValue @{ url = "https://x"; sha256 = (Get-FileHash $archive).Hash.ToLowerInvariant() }
        Write-TextFile $pinFile ($pin | ConvertTo-Json -Depth 4)
        Assert-Equal (Write-FfmpegPin $identity $pinFile) $true

        $target = Join-Path $dir "unpacked"
        New-Item -ItemType Directory -Path $target | Out-Null
        Write-TextFile (Join-Path $target "old.txt") "of an earlier version"
        $bin = Expand-PinnedFfmpeg $archive $target $pinFile
        Assert-Equal $bin (Resolve-Path (Join-Path $target "bin")).Path
        Assert-Equal (@(Get-ChildItem $target | ForEach-Object { $_.Name } | Sort-Object) -join "|") "bin|LICENSE"

        $identity.files["ffmpeg.exe"] = "0" * 64
        Write-FfmpegPin $identity $pinFile | Out-Null
        Assert-Fails "*are not the pinned ones*ffmpeg.exe*" { Expand-PinnedFfmpeg $archive $target $pinFile }
        Add-Content -Path $archive -Value "x"
        Assert-Fails "*is not the pinned FFmpeg*" { Expand-PinnedFfmpeg $archive $target $pinFile }
        $identity.version = "ffmpeg version 2"
        Assert-Equal (Write-FfmpegPin $identity $pinFile) $false
    }
} finally {
    $env:GITHUB_ACTIONS = $onGitHub
    if (Test-Path $testRoot) { Remove-Item -Recurse -Force $testRoot }
}
if ($script:failed -gt 0) {
    Write-Host "$script:failed failed."
    exit 1
}
