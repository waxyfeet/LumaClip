# Checks on the FFmpeg build that goes into a release. Dot-sourced by build-release.ps1 and
# get-ffmpeg.ps1.
# Works in Windows PowerShell 5.1 and PowerShell 7.

# The parts of FFmpeg LumaClip uses that a build can be made without (the ones every build
# has, such as trim or volume, are not listed). A build without one of these still starts,
# so the release would look fine and fall short later on the user's machine: no libplacebo
# means no GPU tone-mapping, no libwebp means no clip thumbnails, and without the two
# bitstream filters no recording can be cut without encoding it again.
$script:RequiredFfmpegFilters = @("libplacebo", "zscale", "tonemap", "eq", "lutyuv", "scale", "select", "amix", "apad", "aresample", "atempo", "loudnorm", "afftdn", "highpass")
$script:RequiredFfmpegBitstreamFilters = @("noise", "setts")
$script:RequiredFfmpegEncoders = @("h264_nvenc", "hevc_nvenc", "av1_nvenc", "aac", "libwebp", "mjpeg", "png", "bmp")

function Invoke-FfmpegList {
    param([string]$FfmpegExe, [string[]]$What)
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

# Returns what the FFmpeg at $FfmpegExe lacks, as "filter <name>", "encoder <name>" and so
# on. An empty result means it has everything.
function Get-FfmpegMissingFeatures {
    param(
        [string]$FfmpegExe,
        [string[]]$Filters = $script:RequiredFfmpegFilters,
        [string[]]$Encoders = $script:RequiredFfmpegEncoders,
        [string[]]$BitstreamFilters = $script:RequiredFfmpegBitstreamFilters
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
    # One name on each line, below a heading that ends with a colon.
    $haveBitstreamFilters = @{}
    foreach ($line in (Invoke-FfmpegList $FfmpegExe "-bsfs")) {
        if ($line -match '^\s*(\w+)\s*$') { $haveBitstreamFilters[$Matches[1]] = $true }
    }
    if ($haveFilters.Count -eq 0 -or $haveEncoders.Count -eq 0 -or $haveBitstreamFilters.Count -eq 0) {
        throw "Could not read the filter or encoder list of '$FfmpegExe'."
    }
    $missing = @()
    foreach ($name in $Filters) { if (-not $haveFilters.ContainsKey($name)) { $missing += "filter $name" } }
    foreach ($name in $Encoders) { if (-not $haveEncoders.ContainsKey($name)) { $missing += "encoder $name" } }
    foreach ($name in $BitstreamFilters) { if (-not $haveBitstreamFilters.ContainsKey($name)) { $missing += "bitstream filter $name" } }
    # Exposure and contrast of an SDR copy are small programs for the graphics card that this
    # option hands over.
    if ($haveFilters.ContainsKey("libplacebo") -and -not ((Invoke-FfmpegList $FfmpegExe @("-h", "filter=libplacebo")) -match "custom_shader_bin")) {
        $missing += "option custom_shader_bin of the filter libplacebo"
    }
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

# Returns whether the pin says where to download this build (get-ffmpeg.ps1 needs that). The
# files themselves do not tell, so it is only known as long as it is the same FFmpeg.
function Write-FfmpegPin {
    param($Identity, [string]$PinFile)
    $pin = [ordered]@{ version = $Identity.version }
    if (Test-Path $PinFile) {
        $before = Get-Content -Raw -Path $PinFile | ConvertFrom-Json
        if ($before.version -eq $Identity.version -and $before.archive) { $pin["archive"] = $before.archive }
    }
    $pin["files"] = $Identity.files
    $json = $pin | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($PinFile, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
    return $pin.Contains("archive")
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

# Unpacks the archive of the pinned FFmpeg into $Destination and checks it. Returns the
# folder with ffmpeg.exe.
function Expand-PinnedFfmpeg {
    param([string]$Archive, [string]$Destination, [string]$PinFile)
    $pin = Get-Content -Raw -Path $PinFile | ConvertFrom-Json
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Archive).Hash
    if ($hash -ne $pin.archive.sha256) {
        throw "'$Archive' is not the pinned FFmpeg: its SHA-256 is $hash, not $($pin.archive.sha256)."
    }
    $unpacked = "$Destination.tmp"
    foreach ($old in @($unpacked, $Destination)) {
        if (Test-Path -LiteralPath $old) { Remove-Item -LiteralPath $old -Recurse -Force }
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::ExtractToDirectory($Archive, $unpacked)
    # Everything in it is in one folder that is named after the version.
    $inside = @(Get-ChildItem -LiteralPath $unpacked)
    if ($inside.Count -ne 1) { throw "'$Archive' does not hold one folder but $($inside.Count) things." }
    Move-Item -LiteralPath $inside[0].FullName -Destination $Destination
    Remove-Item -LiteralPath $unpacked
    $binDir = Join-Path $Destination "bin"
    $differences = Compare-FfmpegPin (Get-FfmpegBuildIdentity $binDir) $PinFile
    if ($differences.Count -gt 0) {
        throw "The files in '$Archive' are not the pinned ones: $($differences -join '; ')."
    }
    return (Resolve-Path -LiteralPath $binDir).Path
}
