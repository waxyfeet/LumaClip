# Checks on the FFmpeg build that goes into a release. Dot-sourced by build-release.ps1.
# Works in Windows PowerShell 5.1 and PowerShell 7.

# The parts of FFmpeg LumaClip uses that a build can be made without (the ones every build
# has, such as trim or volume, are not listed). A build without one of these still starts,
# so the release would look fine and fall short later on the user's machine: no libplacebo
# means no GPU tone-mapping, no libwebp means no clip thumbnails.
$script:RequiredFfmpegFilters = @("libplacebo", "zscale", "tonemap", "eq", "scale", "amix", "atempo", "loudnorm", "afftdn", "highpass")
$script:RequiredFfmpegEncoders = @("h264_nvenc", "hevc_nvenc", "av1_nvenc", "aac", "libwebp", "mjpeg", "png", "bmp")

function Invoke-FfmpegList {
    param([string]$FfmpegExe, [string]$What)
    # Only what FFmpeg writes to standard output is wanted. With the caller's
    # $ErrorActionPreference = "Stop", Windows PowerShell turns any line FFmpeg writes to
    # standard error into an error that ends the script, even when FFmpeg succeeded.
    $ErrorActionPreference = "Continue"
    $lines = & $FfmpegExe -hide_banner $What 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "'$FfmpegExe $What' failed with exit code $LASTEXITCODE."
    }
    return @($lines | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] } | ForEach-Object { "$_" })
}

# Returns what the FFmpeg at $FfmpegExe lacks, as "filter <name>" / "encoder <name>".
# An empty result means it has everything.
function Get-FfmpegMissingFeatures {
    param(
        [string]$FfmpegExe,
        [string[]]$Filters = $script:RequiredFfmpegFilters,
        [string[]]$Encoders = $script:RequiredFfmpegEncoders
    )
    # " .. libplacebo        N->V       Apply various GPU filters from libplacebo"
    # (older FFmpeg versions print three flag characters)
    $haveFilters = @{}
    foreach ($line in (Invoke-FfmpegList $FfmpegExe "-filters")) {
        if ($line -match '^\s*[A-Z.|]{2,3}\s+(\S+)\s+\S+->\S+') { $haveFilters[$Matches[1]] = $true }
    }
    # " V....D h264_nvenc           NVIDIA NVENC H.264 encoder"
    $haveEncoders = @{}
    foreach ($line in (Invoke-FfmpegList $FfmpegExe "-encoders")) {
        if ($line -match '^\s*[VAS][A-Z.]{5}\s+(\S+)') { $haveEncoders[$Matches[1]] = $true }
    }
    if ($haveFilters.Count -eq 0 -or $haveEncoders.Count -eq 0) {
        throw "Could not read the filter or encoder list of '$FfmpegExe'."
    }
    $missing = @()
    foreach ($name in $Filters) { if (-not $haveFilters.ContainsKey($name)) { $missing += "filter $name" } }
    foreach ($name in $Encoders) { if (-not $haveEncoders.ContainsKey($name)) { $missing += "encoder $name" } }
    return ,$missing
}

# What identifies the build in $BinDir: its version line and the SHA-256 of every program
# and library that would be bundled.
function Get-FfmpegBuildIdentity {
    param([string]$BinDir)
    $versionLine = (Invoke-FfmpegList (Join-Path $BinDir "ffmpeg.exe") "-version") | Select-Object -First 1
    $files = [ordered]@{}
    $bundled = @(Get-ChildItem -Path $BinDir -File | Where-Object {
        $_.Name -in @("ffmpeg.exe", "ffprobe.exe") -or $_.Extension -eq ".dll"
    } | Sort-Object Name)
    foreach ($file in $bundled) {
        $files[$file.Name.ToLowerInvariant()] = (Get-FileHash -Algorithm SHA256 -Path $file.FullName).Hash.ToLowerInvariant()
    }
    return [ordered]@{ version = "$versionLine"; files = $files }
}

function Write-FfmpegPin {
    param($Identity, [string]$PinFile)
    $json = $Identity | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($PinFile, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
}

# Returns how the build described by $Identity differs from the one pinned in $PinFile.
# An empty result means it is the pinned build.
function Compare-FfmpegPin {
    param($Identity, [string]$PinFile)
    $pin = Get-Content -Raw -Path $PinFile | ConvertFrom-Json
    $pinned = @{}
    foreach ($prop in $pin.files.PSObject.Properties) { $pinned[$prop.Name] = "$($prop.Value)" }
    $differences = @()
    if ("$($pin.version)" -ne $Identity.version) {
        $differences += "version: pinned '$($pin.version)', found '$($Identity.version)'"
    }
    foreach ($name in $Identity.files.Keys) {
        if (-not $pinned.ContainsKey($name)) {
            $differences += "$name is not in the pinned build"
        } elseif ($pinned[$name] -ne $Identity.files[$name]) {
            $differences += "$name has a different SHA-256"
        }
    }
    foreach ($name in $pinned.Keys) {
        if (-not $Identity.files.Contains($name)) { $differences += "$name of the pinned build is missing" }
    }
    return ,$differences
}
