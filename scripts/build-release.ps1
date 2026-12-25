# Builds LumaClip.exe and packs it with FFmpeg into dist\LumaClipSetup.exe. Nothing is
# downloaded, except crates that Cargo has not seen yet, and nothing is published.
[CmdletBinding()]
param(
    [string]$FfmpegDir = "",
    # Only one step, so that what it makes can be signed before the next one: the programs,
    # the setup with the programs in it, or the texts that go with the finished setup.
    [ValidateSet("Programs", "Setup", "Texts")]
    [string]$Only,
    [switch]$Offline,
    # Record the FFmpeg build found now in scripts\ffmpeg-pin.json as the one releases
    # are made with, and build nothing. Do this on purpose after updating FFmpeg, and
    # commit the file.
    [switch]$WriteFfmpegPin,

    # The rest is for development. A setup made with one of these is called
    # LumaClipSetup-dev.exe.
    # Build from files that are not committed, or a commit that is not on GitHub.
    [switch]$AllowLocalChanges,
    [switch]$SkipFrontend,
    [switch]$AllowStaticFfmpeg,
    # Build an installer without FFmpeg: exports will not work unless the user has FFmpeg
    # on PATH.
    [switch]$NoFfmpeg,
    # Build although the FFmpeg found is not the pinned one.
    [switch]$IgnoreFfmpegPin,
    # Build although the FFmpeg found lacks a filter or encoder LumaClip uses.
    [switch]$AllowIncompleteFfmpeg
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$distDir = Join-Path $RepoRoot "dist"
$stubSrc = Join-Path $RepoRoot "target\release\lumaclip-installer.exe"
. (Join-Path $PSScriptRoot "release-parts.ps1")
Push-Location $RepoRoot

try {
    function Complete-Setup {
        Write-Host "[build-release] Packing the setup..."
        $setup = New-Setup $distDir $stubSrc
        Write-Host "[build-release] Packed $setup"
    }

    function Complete-Texts {
        Write-ReleaseTexts $distDir
        Write-Host "[build-release] Wrote SHA256SUMS.txt, release-notes.md and build-info.json in ${distDir}:"
        Get-Content (Join-Path $distDir "SHA256SUMS.txt") | Write-Host
    }

    if ($Only -eq "Setup") { Complete-Setup; return }
    if ($Only -eq "Texts") { Complete-Texts; return }

    function Test-SharedFfmpegDir {
        param([string]$DirPath)
        $hasDll = $null -ne (Get-ChildItem -Path $DirPath -Filter "avcodec-*.dll" -ErrorAction SilentlyContinue | Select-Object -First 1)
        return $hasDll
    }

    function Find-FfmpegBinDir {
        param(
            [string]$ExplicitDir,
            [switch]$AllowStatic
        )

        if ($ExplicitDir) {
            $ff = Join-Path $ExplicitDir "ffmpeg.exe"
            $fp = Join-Path $ExplicitDir "ffprobe.exe"
            if ((Test-Path $ff) -and (Test-Path $fp)) {
                $resolved = (Resolve-Path $ExplicitDir).Path
                if (-not (Test-SharedFfmpegDir $resolved) -and ((Get-Item $ff).Length -gt 80MB) -and (-not $AllowStatic)) {
                    Write-Warning "Skipping large static FFmpeg build (>80 MB) at '$resolved'. Install a shared build (winget install Gyan.FFmpeg.Shared) or pass -AllowStaticFfmpeg to bundle static binaries."
                    return $null
                }
                return $resolved
            }
            throw "Provided -FfmpegDir '$ExplicitDir' does not contain both ffmpeg.exe and ffprobe.exe."
        }

        if ($env:LOCALAPPDATA) {
            $sharedGlob = Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages\Gyan.FFmpeg.Shared*\*\bin"
            foreach ($dir in (Get-Item $sharedGlob -ErrorAction SilentlyContinue)) {
                $ff = Join-Path $dir.FullName "ffmpeg.exe"
                $fp = Join-Path $dir.FullName "ffprobe.exe"
                if ((Test-Path $ff) -and (Test-Path $fp) -and (Test-SharedFfmpegDir $dir.FullName)) {
                    return $dir.FullName
                }
            }
        }

        $ffCmd = Get-Command ffmpeg.exe -ErrorAction SilentlyContinue
        if ($ffCmd) {
            $dir = Split-Path -Parent $ffCmd.Source
            $ff = Join-Path $dir "ffmpeg.exe"
            $fp = Join-Path $dir "ffprobe.exe"
            # A small ffmpeg.exe with no avcodec DLL next to it is a shared build without its
            # libraries or a package-manager shim (winget Links, Chocolatey, Scoop): bundling
            # it would ship an FFmpeg that cannot start.
            if ((Test-Path $fp) -and ((Test-SharedFfmpegDir $dir) -or $AllowStatic)) {
                return $dir
            }
        }

        return $null
    }

    function Ensure-MsvcEnv {
        if (Get-Command cl.exe -ErrorAction SilentlyContinue) {
            return
        }
        $vcvars = $null
        $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
        if (Test-Path $vswhere) {
            $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1
            if (-not $vsPath) {
                $vsPath = & $vswhere -latest -products * -property installationPath 2>$null | Select-Object -First 1
            }
            if ($vsPath) {
                $candidate = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
                if (Test-Path $candidate) {
                    $vcvars = $candidate
                }
            }
        }
        if (-not $vcvars) {
            foreach ($pf in @(${env:ProgramFiles}, ${env:ProgramFiles(x86)})) {
                if (-not $pf) { continue }
                foreach ($yr in @("2022", "2025", "2019")) {
                    foreach ($ed in @("Community", "Professional", "Enterprise", "BuildTools")) {
                        $candidate = Join-Path $pf "Microsoft Visual Studio\$yr\$ed\VC\Auxiliary\Build\vcvars64.bat"
                        if (Test-Path $candidate) {
                            $vcvars = $candidate
                            break
                        }
                    }
                    if ($vcvars) { break }
                }
                if ($vcvars) { break }
            }
        }
        if (-not $vcvars) {
            throw "Visual Studio C++ x64 build tools (vcvars64.bat) not found."
        }
        Write-Host "[build-release] Importing MSVC x64 environment from $vcvars"
        $envLines = cmd /c "`"$vcvars`" >nul && set"
        foreach ($line in $envLines) {
            $eq = $line.IndexOf('=')
            if ($eq -gt 0) {
                $name = $line.Substring(0, $eq)
                $val = $line.Substring($eq + 1)
                [Environment]::SetEnvironmentVariable($name, $val, "Process")
            }
        }
    }

    if ($NoFfmpeg -and $WriteFfmpegPin) {
        throw "[build-release] -WriteFfmpegPin needs an FFmpeg to pin: do not combine it with -NoFfmpeg."
    }
    $ffBinDir = if ($NoFfmpeg) { $null } else { Find-FfmpegBinDir -ExplicitDir $FfmpegDir -AllowStatic:$AllowStaticFfmpeg }
    if ($ffBinDir) {
        Write-Host "[build-release] Bundling FFmpeg + ffprobe (+ shared DLLs) from: $ffBinDir"
    } elseif ($NoFfmpeg) {
        Write-Warning "[build-release] -NoFfmpeg: building LumaClipSetup.exe with LumaClip.exe only. Exports need FFmpeg on PATH on the target machine."
    } else {
        # The installer tells users FFmpeg is bundled and removes any FFmpeg already in the
        # install folder, so a release without it must not be produced by accident.
        throw "[build-release] Shared FFmpeg build (ffmpeg.exe + ffprobe.exe + avcodec-*.dll) not found. Install 'winget install Gyan.FFmpeg.Shared', pass -FfmpegDir <shared-bin>, or pass -NoFfmpeg for a development build without FFmpeg."
    }

    # Before anything is built: is this an FFmpeg that can do what LumaClip asks of it,
    # and is it the build releases are meant to be made with? Before, whatever FFmpeg was
    # found went into the installer as long as it started.
    if ($ffBinDir) {
        . (Join-Path $PSScriptRoot "ffmpeg-checks.ps1")
        $ffMissing = Get-FfmpegMissingFeatures (Join-Path $ffBinDir "ffmpeg.exe")
        if ($ffMissing.Count -gt 0) {
            $ffMissingText = "The FFmpeg in '$ffBinDir' lacks: $($ffMissing -join ', '). What needs these (exports, thumbnails, previews) would fail or fall back to a slower path."
            if ($AllowIncompleteFfmpeg) {
                Write-Warning "[build-release] $ffMissingText"
            } else {
                throw "[build-release] $ffMissingText Use a full shared build (winget install Gyan.FFmpeg.Shared), or pass -AllowIncompleteFfmpeg for a development build."
            }
        }

        $ffIdentity = Get-FfmpegBuildIdentity $ffBinDir
        $ffPinFile = Join-Path $PSScriptRoot "ffmpeg-pin.json"
        Write-Host "[build-release] FFmpeg: $($ffIdentity.version)"
        Write-Host "[build-release] ffmpeg.exe SHA-256: $($ffIdentity.files['ffmpeg.exe'])"
        if ($WriteFfmpegPin) {
            $ffHasArchive = Write-FfmpegPin $ffIdentity $ffPinFile
            Write-Host "[build-release] Pinned this FFmpeg build in $ffPinFile. Commit that file, then build."
            if (-not $ffHasArchive) {
                Write-Warning "[build-release] The automatic builds have to download this FFmpeg: add ""archive"" to the file, with the ""url"" of its ZIP file and the ""sha256"" of that."
            }
            return
        } elseif (Test-Path $ffPinFile) {
            $ffPinDiff = Compare-FfmpegPin $ffIdentity $ffPinFile
            if ($ffPinDiff.Count -gt 0) {
                $ffPinText = "The FFmpeg in '$ffBinDir' is not the pinned build: $($ffPinDiff -join '; ')."
                if ($IgnoreFfmpegPin) {
                    Write-Warning "[build-release] $ffPinText"
                } else {
                    throw "[build-release] $ffPinText If the change is intended, run again with -WriteFfmpegPin and commit scripts\ffmpeg-pin.json; pass -IgnoreFfmpegPin for a development build."
                }
            } else {
                Write-Host "[build-release] FFmpeg matches the pinned build."
            }
        } else {
            Write-Warning "[build-release] No scripts\ffmpeg-pin.json: the FFmpeg build is not pinned. Run with -WriteFfmpegPin to pin this one."
        }
    }

    # Which source this is. A setup has to say that itself, and others have to be able to
    # look at the same source.
    $commitState = Get-CommitState $RepoRoot
    if ($commitState.Problems.Count -gt 0 -and -not $AllowLocalChanges) {
        throw "[build-release] This is not something to release: $($commitState.Problems -join ', and '). Commit and push first, or pass -AllowLocalChanges for a development build."
    }
    $version = Get-ReleaseVersion $RepoRoot $commitState.Tags
    $notARelease = @()
    foreach ($name in @("AllowLocalChanges", "SkipFrontend", "AllowStaticFfmpeg", "NoFfmpeg", "IgnoreFfmpegPin", "AllowIncompleteFfmpeg")) {
        if ($PSBoundParameters[$name]) { $notARelease += "made with -$name" }
    }
    $notARelease += $commitState.Problems
    Write-Host "[build-release] LumaClip $version from commit $($commitState.Commit) of $($commitState.Day)"
    # The build scripts of LumaClip and of setup write them into the programs.
    $env:LUMACLIP_COMMIT = $commitState.Commit
    $env:LUMACLIP_BUILD_DATE = $commitState.Day
    # Rust keeps the names of source files in a program, to say where it crashed. The folders of
    # this PC are left out: they would tell everybody who is signed in here.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
    $env:CARGO_ENCODED_RUSTFLAGS = @("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$RepoRoot=lumaclip") -join [char]0x1f

    if (-not $SkipFrontend) {
        node "scripts\check-node-modules.mjs"
        if ($LASTEXITCODE -ne 0) {
            throw "[build-release] The window would be built with other packages than the ones in package-lock.json. Run: npm --prefix apps\lumaclip-studio ci"
        }
    }

    New-Item -ItemType Directory -Force -Path $distDir | Out-Null
    # What an earlier build left must not get into this one, or be taken for it.
    Get-ChildItem -Path $distDir -Filter "*.dll" -ErrorAction SilentlyContinue | Remove-Item -Force
    foreach ($name in @("LumaClip.exe", "LumaClipUninstaller.exe", "LumaClipSetup.exe", "LumaClipSetup-dev.exe", "ffmpeg.exe", "ffprobe.exe",
            "LUMACLIP-LICENSE.txt", "THIRD-PARTY-NOTICES.txt", "FFMPEG-LICENSE.txt", "FFMPEG-README.txt",
            "build-info.json", "SHA256SUMS.txt", "release-notes.md")) {
        $stale = Join-Path $distDir $name
        if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force }
    }

    $cargoOfflineArgs = @()
    if ($Offline) {
        $cargoOfflineArgs = @("--offline")
    }

    Write-Host "[build-release] Collecting the licences of everything LumaClip is made of..."
    # They are in the sources of the crates. Cargo gets the ones it does not have yet.
    foreach ($manifest in @("Cargo.toml", "apps\lumaclip-studio\src-tauri\Cargo.toml")) {
        & cargo fetch --locked --target x86_64-pc-windows-msvc --manifest-path $manifest @cargoOfflineArgs
        if ($LASTEXITCODE -ne 0) {
            throw "cargo fetch for $manifest failed with exit code $LASTEXITCODE"
        }
    }
    Copy-Item -Path "LICENSE" -Destination (Join-Path $distDir "LUMACLIP-LICENSE.txt")
    node "scripts\licenses.mjs" (Join-Path $distDir "THIRD-PARTY-NOTICES.txt")
    if ($LASTEXITCODE -ne 0) {
        throw "[build-release] The licences could not be collected (see above)."
    }

    Ensure-MsvcEnv

    if (-not $SkipFrontend) {
        Write-Host "[build-release] Building LumaClip Studio frontend (tsc && vite build)..."
        npm --prefix "apps\lumaclip-studio" run build
        if ($LASTEXITCODE -ne 0) {
            throw "Frontend build failed with exit code $LASTEXITCODE"
        }
    }

    Write-Host "[build-release] Building release LumaClip.exe (custom-protocol enabled)..."
    & cargo build --manifest-path "apps\lumaclip-studio\src-tauri\Cargo.toml" --release --locked --features custom-protocol @cargoOfflineArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build for LumaClip.exe failed with exit code $LASTEXITCODE"
    }

    Write-Host "[build-release] Building release lumaclip-installer stub..."
    & cargo build --release --locked -p lumaclip-installer @cargoOfflineArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build for lumaclip-installer failed with exit code $LASTEXITCODE"
    }

    # The uninstaller is setup without the files it carries.
    Copy-Item -Force -Path "apps\lumaclip-studio\src-tauri\target\release\LumaClip.exe" -Destination $distDir
    Copy-Item -Force -Path $stubSrc -Destination (Join-Path $distDir "LumaClipUninstaller.exe")
    foreach ($name in @("LumaClip.exe", "LumaClipUninstaller.exe")) {
        if (Test-NamesFolder (Join-Path $distDir $name) $env:USERPROFILE) {
            throw "[build-release] $name names the folder '$env:USERPROFILE', which tells everybody who built it."
        }
    }

    $bundleItems = @("LumaClip.exe", "LUMACLIP-LICENSE.txt", "THIRD-PARTY-NOTICES.txt")

    if ($ffBinDir) {
        $distFfmpeg = Join-Path $distDir "ffmpeg.exe"
        $distFfprobe = Join-Path $distDir "ffprobe.exe"
        Copy-Item -Force -Path (Join-Path $ffBinDir "ffmpeg.exe") -Destination $distFfmpeg
        Copy-Item -Force -Path (Join-Path $ffBinDir "ffprobe.exe") -Destination $distFfprobe
        $bundleItems += @("ffmpeg.exe", "ffprobe.exe")

        # The same files the pin covers (in Windows PowerShell, -Filter "*.dll" alone also
        # matches names such as x.dll_old).
        foreach ($dll in (Get-ChildItem -Path $ffBinDir -Filter "*.dll" -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -eq ".dll" })) {
            Copy-Item -Force -Path $dll.FullName -Destination $distDir
            $bundleItems += $dll.Name
        }

        # FFmpeg is GPL/LGPL: its licence text and build notice must travel with the binaries.
        # Release packages keep them one level above bin\.
        $ffRoot = Split-Path -Parent $ffBinDir
        $noticeMap = [ordered]@{ "LICENSE" = "FFMPEG-LICENSE.txt"; "README.txt" = "FFMPEG-README.txt" }
        foreach ($srcName in $noticeMap.Keys) {
            $noticeSrc = @((Join-Path $ffRoot $srcName), (Join-Path $ffBinDir $srcName)) |
                Where-Object { Test-Path $_ -PathType Leaf } | Select-Object -First 1
            if (-not $noticeSrc) {
                throw "[build-release] No $srcName of FFmpeg in '$ffRoot' or '$ffBinDir'. FFmpeg's licence and the notice where its source is must ship with its binaries: put that file of this FFmpeg build there and run again."
            }
            Copy-Item -Force -Path $noticeSrc -Destination (Join-Path $distDir $noticeMap[$srcName])
            $bundleItems += $noticeMap[$srcName]
        }

        # Prove the staged copies start (all DLLs present) before they go into a release.
        foreach ($tool in @($distFfmpeg, $distFfprobe)) {
            # Collect all output first: piping straight into Select-Object -First 1 stops the
            # pipeline early and leaves $LASTEXITCODE from the previous command.
            $versionOutput = & $tool -hide_banner -version 2>&1
            $versionLine = $versionOutput | Select-Object -First 1
            if ($LASTEXITCODE -ne 0) {
                throw "[build-release] Staged $(Split-Path -Leaf $tool) does not run (exit code $LASTEXITCODE). Check that '$ffBinDir' is a complete FFmpeg build."
            }
            Write-Host "[build-release] Bundled: $versionLine"
        }
    }

    $tools = [ordered]@{
        rustc = "$(rustc --version)"
        node  = "$(node --version)"
    }
    if ($ffBinDir) { $tools.ffmpeg = $ffIdentity.version }
    Write-BuildInfo $distDir (New-BuildInfo $version $commitState $bundleItems $tools $notARelease)

    if ($Only -eq "Programs") { return }
    Complete-Setup
    Complete-Texts
} finally {
    # Or a later build in this window would say that it is this one.
    Remove-Item Env:LUMACLIP_COMMIT, Env:LUMACLIP_BUILD_DATE, Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    Pop-Location
}
