# What build-release.ps1 does besides building: which version and commit this is, packing the
# setup, and the texts that go with a release. Dot-sourced, so that test-scripts.ps1 can try
# it out without building anything. Works in Windows PowerShell 5.1 and PowerShell 7.

# The version as it stands in every file that has to be changed for a new one.
function Get-VersionNumbers {
    param([string]$RepoRoot)
    $places = @(
        @("Cargo.toml", '(?m)^version = "([^"]+)"'),
        @("apps/lumaclip-studio/src-tauri/Cargo.toml", '(?m)^version = "([^"]+)"'),
        @("apps/lumaclip-studio/src-tauri/tauri.conf.json", '"version":\s*"([^"]+)"'),
        @("apps/lumaclip-studio/package.json", '"version":\s*"([^"]+)"'),
        @("apps/lumaclip-studio/package-lock.json", '\A\{\s*"name": "[^"]+",\s*"version": "([^"]+)"'),
        @("docs/index.html", '\bv(\d+\.\d+\.\d+)')
    )
    $versions = [ordered]@{}
    foreach ($place in $places) {
        $found = [regex]::Matches([System.IO.File]::ReadAllText((Join-Path $RepoRoot $place[0])), $place[1])
        if ($found.Count -eq 0) { throw "There is no version in $($place[0])." }
        $versions[$place[0]] = @($found | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique) -join " and "
    }
    return $versions
}

# The version of this build. All files have to agree on it, and a "v" tag on the commit too.
function Get-ReleaseVersion {
    param([string]$RepoRoot, [string[]]$Tags = @())
    $versions = Get-VersionNumbers $RepoRoot
    $different = @($versions.Values | Sort-Object -Unique)
    if ($different.Count -ne 1) {
        $list = @($versions.Keys | ForEach-Object { "$_ says $($versions[$_])" }) -join "; "
        throw "The version is not the same everywhere: $list."
    }
    $version = $different[0]
    if ($Tags.Count -gt 0 -and $Tags -notcontains "v$version") {
        throw "The commit has the tag $($Tags -join ', '), but the version in the files is $version."
    }
    return $version
}

# The commit a build is made from: its short id (with a "+" when files were changed since),
# its day, its version tags, and what keeps others from building the same from GitHub.
function Get-CommitState {
    param([string]$RepoRoot)
    # With "Stop", Windows PowerShell ends the script at anything git says on standard error.
    $ErrorActionPreference = "Continue"
    $commit = git -C $RepoRoot rev-parse --short HEAD 2>$null
    if ($LASTEXITCODE -ne 0) { throw "'$RepoRoot' is not a git repository, or git is not installed." }
    $day = git -C $RepoRoot show -s --format=%cs HEAD
    $tags = @(git -C $RepoRoot tag --list "v*" --points-at HEAD)

    $problems = @()
    # Not "git status": it also names files that a build wrote again with the same content.
    $changed = @(git -C $RepoRoot diff --name-only HEAD 2>$null)
    # Notes lying around in the main folder are nobody's business, a forgotten source file is.
    $new = @(git -C $RepoRoot ls-files --others --exclude-standard -- apps crates scripts)
    if ($changed.Count + $new.Count -gt 0) {
        $names = $changed + $new
        $more = if ($names.Count -gt 5) { " and $($names.Count - 5) more" } else { "" }
        $problems += "there are changes that are not committed ($(@($names | Select-Object -First 5) -join ', ')$more)"
        $commit = "$commit+"
    }
    # What GitHub Actions checks out comes from GitHub, and has no branches of it.
    if ($env:GITHUB_ACTIONS -ne "true" -and @(git -C $RepoRoot branch --remotes --contains HEAD).Count -eq 0) {
        $problems += "the commit is not on GitHub yet"
    }
    return [pscustomobject]@{ Commit = "$commit"; Day = "$day"; Tags = $tags; Problems = $problems }
}

# Writes a setup with the files it carries: the program, a ZIP, and at the end where the ZIP
# begins and how long it is. crates\lumaclip-installer\src\bundle.rs reads it; a test there
# packs a setup with this function.
function Write-SetupFile {
    param([string]$Program, [System.Collections.IDictionary]$Files, [string]$Destination)
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $tempZip = "$Destination.zip"
    $tempSetup = "$Destination.tmp"
    Remove-Item -Force $tempZip, $tempSetup, $Destination -ErrorAction SilentlyContinue
    try {
        $zipArchive = [System.IO.Compression.ZipFile]::Open($tempZip, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($name in $Files.Keys) {
                [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $zipArchive, $Files[$name], $name, [System.IO.Compression.CompressionLevel]::Optimal
                ) | Out-Null
            }
        } finally {
            $zipArchive.Dispose()
        }

        $outStream = [System.IO.File]::Create($tempSetup)
        try {
            foreach ($part in @($Program, $tempZip)) {
                $inStream = [System.IO.File]::OpenRead($part)
                try { $inStream.CopyTo($outStream) } finally { $inStream.Dispose() }
            }
            $writer = New-Object System.IO.BinaryWriter($outStream, [System.Text.Encoding]::ASCII, $true)
            try {
                $writer.Write([UInt64](Get-Item -LiteralPath $Program).Length)
                $writer.Write([UInt64](Get-Item -LiteralPath $tempZip).Length)
                $writer.Write([System.Text.Encoding]::ASCII.GetBytes("LUMAPKG1"))
            } finally {
                $writer.Dispose()
            }
        } finally {
            $outStream.Dispose()
        }
        Move-Item -LiteralPath $tempSetup -Destination $Destination
    } finally {
        Remove-Item -Force $tempZip, $tempSetup -ErrorAction SilentlyContinue
    }
}

function Write-TextFile {
    param([string]$Path, [string[]]$Lines)
    [System.IO.File]::WriteAllText($Path, ($Lines -join "`n") + "`n", (New-Object System.Text.UTF8Encoding($false)))
}

# Whether a folder is named in a program, whatever the program does with it.
function Test-NamesFolder {
    param([string]$Program, [string]$Folder)
    # One character for each byte: a program is no text, but this finds text in it.
    $bytes = [System.Text.Encoding]::GetEncoding(28591)
    $content = $bytes.GetString([System.IO.File]::ReadAllBytes($Program))
    foreach ($form in @([System.Text.Encoding]::UTF8, [System.Text.Encoding]::Unicode)) {
        $name = $bytes.GetString($form.GetBytes($Folder))
        if ($content.IndexOf($name, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    return $false
}

# Whether Windows accepts the signature of a file.
function Test-Signed {
    param([string]$Path)
    return (Get-AuthenticodeSignature -LiteralPath $Path).Status -eq "Valid"
}

# What is known about a build is in dist\build-info.json. The step that builds the programs
# begins it, the last step completes it.
function Read-BuildInfo {
    param([string]$DistDir)
    $file = Join-Path $DistDir "build-info.json"
    if (-not (Test-Path -LiteralPath $file)) { throw "Nothing was built in '$DistDir' yet." }
    return Get-Content -Raw -LiteralPath $file | ConvertFrom-Json
}

function Write-BuildInfo {
    param([string]$DistDir, $Info)
    $json = ($Info | ConvertTo-Json -Depth 5) -replace "`r`n", "`n"
    Write-TextFile (Join-Path $DistDir "build-info.json") $json
}

# $Files are the names of what goes into the setup. $NotARelease says why this is only a
# build for development; such a setup must not be taken for a release and gets another name.
function New-BuildInfo {
    param(
        [string]$Version,
        [pscustomobject]$CommitState,
        [string[]]$Files,
        [System.Collections.IDictionary]$Tools,
        [string[]]$NotARelease = @()
    )
    $info = [ordered]@{
        version = $Version
        commit  = $CommitState.Commit
        date    = $CommitState.Day
        built   = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm", [cultureinfo]::InvariantCulture) + " UTC"
    }
    if ($env:GITHUB_ACTIONS -eq "true") {
        $info.run = "$env:GITHUB_SERVER_URL/$env:GITHUB_REPOSITORY/actions/runs/$env:GITHUB_RUN_ID"
    }
    if ($NotARelease.Count -gt 0) { $info.notARelease = $NotARelease }
    $info.tools = $Tools
    $info.setup = if ($NotARelease.Count -gt 0) { "LumaClipSetup-dev.exe" } else { "LumaClipSetup.exe" }
    $info.files = $Files
    return [pscustomobject]$info
}

# Packs the setup from what was built in $DistDir and returns its path.
function New-Setup {
    param([string]$DistDir, [string]$Program)
    $info = Read-BuildInfo $DistDir
    $files = [ordered]@{}
    foreach ($name in $info.files) { $files[$name] = Join-Path $DistDir $name }
    # Setup leaves a part of itself as the uninstaller. That part has no signature, so a
    # signed setup brings an uninstaller that is signed itself.
    $uninstaller = Join-Path $DistDir "LumaClipUninstaller.exe"
    if (Test-Signed $uninstaller) { $files["LumaClipUninstaller.exe"] = $uninstaller }
    $setup = Join-Path $DistDir $info.setup
    Write-SetupFile $Program $files $setup
    return $setup
}

# The texts that go with the finished setup in $DistDir: SHA256SUMS.txt, release-notes.md with
# how to check the download, and the hashes in build-info.json. Signing changes the setup, so
# this comes last.
function Write-ReleaseTexts {
    param([string]$DistDir)
    $info = Read-BuildInfo $DistDir
    $name = $info.setup
    $isSigned = Test-Signed (Join-Path $DistDir $name)
    $hashes = [ordered]@{}
    foreach ($file in @($name) + $info.files) {
        $hashes[$file] = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $DistDir $file)).Hash.ToLowerInvariant()
    }
    $info | Add-Member -Force -NotePropertyName signed -NotePropertyValue $isSigned
    $info | Add-Member -Force -NotePropertyName sha256 -NotePropertyValue ([pscustomobject]$hashes)
    Write-BuildInfo $DistDir $info
    Write-TextFile (Join-Path $DistDir "SHA256SUMS.txt") "$($hashes[$name])  $name"

    $notes = @("## Before you install", "")
    if ($isSigned) {
        $notes += "``$name`` is signed. Windows shows who signed it when you open it."
    } else {
        $notes += "``$name`` is not signed, so Windows may say ""Windows protected your PC"" when you open it. Choose **More info**, then **Run anyway**."
    }
    $notes += @(
        "",
        "To check that you have the right file, open PowerShell in the folder it is in and run this. It has to print the same characters as the line below it:",
        "",
        '```powershell',
        "(Get-FileHash .\$name).Hash",
        '```',
        "",
        '```text',
        $hashes[$name].ToUpperInvariant(),
        '```'
    )
    if ($info.run) {
        $notes += @(
            "",
            "It was built on GitHub from commit $($info.commit). To check that, use the GitHub command line: ``gh attestation verify $name --repo $env:GITHUB_REPOSITORY``"
        )
    }
    Write-TextFile (Join-Path $DistDir "release-notes.md") $notes
}
