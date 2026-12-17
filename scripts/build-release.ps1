[CmdletBinding()]
param(
    [string]$FfmpegDir = "",
    [switch]$AllowStaticFfmpeg,
    [switch]$SkipFrontend,
    [switch]$Offline,
    # Build an installer without FFmpeg (development only: exports will not work
    # unless the user has FFmpeg on PATH).
    [switch]$NoFfmpeg,
    # Record the FFmpeg build found now in scripts\ffmpeg-pin.json as the one releases
    # are made with. Do this on purpose after updating FFmpeg, and commit the file.
    [switch]$WriteFfmpegPin,
    # Build although the FFmpeg found is not the pinned one (development only).
    [switch]$IgnoreFfmpegPin,
    # Build although the FFmpeg found lacks a filter or encoder LumaClip uses
    # (development only).
    [switch]$AllowIncompleteFfmpeg
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $RepoRoot

try {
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
            Write-FfmpegPin $ffIdentity $ffPinFile
            Write-Host "[build-release] Pinned this FFmpeg build in $ffPinFile. Commit that file."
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

    Ensure-MsvcEnv

    if (-not $SkipFrontend) {
        Write-Host "[build-release] Building LumaClip Studio frontend (tsc && vite build)..."
        npm --prefix "apps\lumaclip-studio" run build
        if ($LASTEXITCODE -ne 0) {
            throw "Frontend build failed with exit code $LASTEXITCODE"
        }
    }

    $cargoOfflineArgs = @()
    if ($Offline) {
        $cargoOfflineArgs = @("--offline")
    }

    Write-Host "[build-release] Building release LumaClip.exe (custom-protocol enabled)..."
    & cargo build --manifest-path "apps\lumaclip-studio\src-tauri\Cargo.toml" --release --features custom-protocol @cargoOfflineArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build for LumaClip.exe failed with exit code $LASTEXITCODE"
    }

    Write-Host "[build-release] Building release lumaclip-installer stub..."
    & cargo build --release -p lumaclip-installer @cargoOfflineArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build for lumaclip-installer failed with exit code $LASTEXITCODE"
    }

    $distDir = Join-Path $RepoRoot "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null

    # Clean stale staged FFmpeg exes/DLLs so dist\ matches the current bundle
    Get-ChildItem -Path $distDir -Filter "*.dll" -ErrorAction SilentlyContinue | Remove-Item -Force
    Remove-Item -Force (Join-Path $distDir "ffmpeg.exe"), (Join-Path $distDir "ffprobe.exe") -ErrorAction SilentlyContinue

    $appSrc = Join-Path $RepoRoot "apps\lumaclip-studio\src-tauri\target\release\LumaClip.exe"
    $stubSrc = Join-Path $RepoRoot "target\release\lumaclip-installer.exe"
    $distApp = Join-Path $distDir "LumaClip.exe"
    $distSetup = Join-Path $distDir "LumaClipSetup.exe"
    $tempZip = Join-Path $distDir "lumaclip_bundle.tmp.zip"

    Copy-Item -Force -Path $appSrc -Destination $distApp

    $bundleItems = New-Object System.Collections.Generic.List[hashtable]
    $bundleItems.Add(@{ Path = $distApp; Entry = "LumaClip.exe" })

    if ($ffBinDir) {
        $distFfmpeg = Join-Path $distDir "ffmpeg.exe"
        $distFfprobe = Join-Path $distDir "ffprobe.exe"
        Copy-Item -Force -Path (Join-Path $ffBinDir "ffmpeg.exe") -Destination $distFfmpeg
        Copy-Item -Force -Path (Join-Path $ffBinDir "ffprobe.exe") -Destination $distFfprobe
        $bundleItems.Add(@{ Path = $distFfmpeg; Entry = "ffmpeg.exe" })
        $bundleItems.Add(@{ Path = $distFfprobe; Entry = "ffprobe.exe" })

        # The same files the pin covers (in Windows PowerShell, -Filter "*.dll" alone also
        # matches names such as x.dll_old).
        foreach ($dll in (Get-ChildItem -Path $ffBinDir -Filter "*.dll" -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -eq ".dll" })) {
            $dstDll = Join-Path $distDir $dll.Name
            Copy-Item -Force -Path $dll.FullName -Destination $dstDll
            $bundleItems.Add(@{ Path = $dstDll; Entry = $dll.Name })
        }

        # FFmpeg is GPL/LGPL: its licence text and build notice must travel with the binaries.
        # Release packages keep them one level above bin\.
        $ffRoot = Split-Path -Parent $ffBinDir
        $noticeMap = [ordered]@{ "LICENSE" = "FFMPEG-LICENSE.txt"; "README.txt" = "FFMPEG-README.txt" }
        $licenseBundled = $false
        foreach ($srcName in $noticeMap.Keys) {
            $noticeSrc = @((Join-Path $ffRoot $srcName), (Join-Path $ffBinDir $srcName)) |
                Where-Object { Test-Path $_ -PathType Leaf } | Select-Object -First 1
            if ($noticeSrc) {
                $noticeDst = Join-Path $distDir $noticeMap[$srcName]
                Copy-Item -Force -Path $noticeSrc -Destination $noticeDst
                $bundleItems.Add(@{ Path = $noticeDst; Entry = $noticeMap[$srcName] })
                if ($srcName -eq "LICENSE") { $licenseBundled = $true }
            }
        }
        if (-not $licenseBundled) {
            throw "[build-release] No FFmpeg LICENSE file found in '$ffRoot' or '$ffBinDir'. FFmpeg's licence text must ship with its binaries: put the LICENSE file of that FFmpeg build there and run again."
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

    if (Test-Path $tempZip) {
        Remove-Item -Force $tempZip
    }

    Write-Host "[build-release] Compressing release payload ($($bundleItems.Count) file(s))..."
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zipArchive = [System.IO.Compression.ZipFile]::Open($tempZip, [System.IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($item in $bundleItems) {
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zipArchive,
                $item.Path,
                $item.Entry,
                [System.IO.Compression.CompressionLevel]::Optimal
            ) | Out-Null
        }
    } finally {
        $zipArchive.Dispose()
    }

    Write-Host "[build-release] Writing self-extracting dist\LumaClipSetup.exe..."
    $tempSetup = Join-Path $distDir "LumaClipSetup.tmp.exe"
    $stubLen = (Get-Item $stubSrc).Length
    $zipLen = (Get-Item $tempZip).Length

    $outStream = [System.IO.File]::Create($tempSetup)
    try {
        $stubStream = [System.IO.File]::OpenRead($stubSrc)
        try {
            $stubStream.CopyTo($outStream)
        } finally {
            $stubStream.Dispose()
        }

        $zipStream = [System.IO.File]::OpenRead($tempZip)
        try {
            $zipStream.CopyTo($outStream)
        } finally {
            $zipStream.Dispose()
        }

        $bw = New-Object System.IO.BinaryWriter($outStream, [System.Text.Encoding]::ASCII, $true)
        try {
            $bw.Write([UInt64]$stubLen)
            $bw.Write([UInt64]$zipLen)
            $bw.Write([System.Text.Encoding]::ASCII.GetBytes("LUMAPKG1"))
        } finally {
            $bw.Dispose()
        }
    } finally {
        $outStream.Dispose()
        if (Test-Path $tempZip) {
            Remove-Item -Force $tempZip
        }
    }

    if (Test-Path $distSetup) {
        Remove-Item -Force $distSetup
    }
    Move-Item -Force -Path $tempSetup -Destination $distSetup

    Write-Host "[build-release] Staged artifacts in dist\:"
    Get-Item $distApp, $distSetup | Select-Object Name, Length | Format-Table -AutoSize
} finally {
    Pop-Location
}
