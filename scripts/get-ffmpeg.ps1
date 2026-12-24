# Downloads the FFmpeg that releases are made with (scripts\ffmpeg-pin.json), checks every
# file of it and prints the folder with ffmpeg.exe. For the automatic builds, and for running
# the export tests with the FFmpeg that users get:
#   $env:PATH = "$(scripts\get-ffmpeg.ps1);$env:PATH"
[CmdletBinding()]
param([string]$Destination = "")

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "ffmpeg-checks.ps1")
$pinFile = Join-Path $PSScriptRoot "ffmpeg-pin.json"
if (-not $Destination) {
    $Destination = Join-Path (Split-Path -Parent $PSScriptRoot) "target\ffmpeg"
}

# There already, for example from the cache of an earlier build?
$binDir = Join-Path $Destination "bin"
if (Test-Path (Join-Path $binDir "ffmpeg.exe")) {
    if ((Compare-FfmpegPin (Get-FfmpegBuildIdentity $binDir) $pinFile).Count -eq 0) {
        return (Resolve-Path -LiteralPath $binDir).Path
    }
}

$pin = Get-Content -Raw -Path $pinFile | ConvertFrom-Json
if (-not $pin.archive) {
    throw "scripts\ffmpeg-pin.json does not say where to download this FFmpeg. Add its ""archive"" (url and sha256)."
}
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
$archive = "$Destination.zip"
# curl is a part of Windows 11.
& "$env:SystemRoot\System32\curl.exe" --fail --location --proto "=https" --retry 5 --retry-all-errors --silent --show-error --output $archive $pin.archive.url
if ($LASTEXITCODE -ne 0) { throw "Downloading $($pin.archive.url) failed (curl exit code $LASTEXITCODE)." }
try {
    Expand-PinnedFfmpeg $archive $Destination $pinFile
} finally {
    Remove-Item -LiteralPath $archive -Force
}
