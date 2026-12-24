# Installs the finished setup in dist\ the way a user does, installs it again as an update,
# removes it, and looks at what is there each time. It changes what is installed on the
# computer, so it only runs on the ones that GitHub throws away afterwards.
$ErrorActionPreference = "Stop"
if ($env:GITHUB_ACTIONS -ne "true") {
    throw "This installs and removes LumaClip. It only runs in GitHub Actions."
}
. (Join-Path $PSScriptRoot "release-parts.ps1")

$distDir = Join-Path (Split-Path -Parent $PSScriptRoot) "dist"
$info = Read-BuildInfo $distDir
$folder = Join-Path $env:LOCALAPPDATA "LumaClip"
$appsEntry = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\LumaClip"
$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$shortcut = Join-Path ([Environment]::GetFolderPath("Desktop")) "LumaClip.lnk"
$ownFile = Join-Path $folder "LumaClip\data\of-the-user.txt"

function Assert-That {
    param([bool]$IsTrue, [string]$What)
    if (-not $IsTrue) { throw "Not true: $What." }
}

function Invoke-Silently {
    param([string]$Program, [string[]]$Arguments)
    $process = Start-Process -FilePath $Program -ArgumentList $Arguments -Wait -PassThru
    Assert-That ($process.ExitCode -eq 0) "$(Split-Path -Leaf $Program) $Arguments ends with 0 (it was $($process.ExitCode))"
}

function Assert-Installed {
    foreach ($name in $info.files) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $folder $name)).Hash
        Assert-That ($hash -eq $info.sha256.$name) "$name is the one that was built"
    }
    $expected = @($info.files) + @("installed-files.txt", "LumaClipUninstaller.exe") | Sort-Object
    $there = Get-ChildItem -File -Force -LiteralPath $folder | ForEach-Object { $_.Name } | Sort-Object
    Assert-That ("$there" -eq "$expected") "only these files are there: $expected (there are $there)"
    $entry = Get-ItemProperty $appsEntry
    Assert-That ($entry.DisplayVersion -eq $info.version) "Settings > Apps shows version $($info.version)"
    Assert-That ($entry.InstallLocation -eq $folder) "Settings > Apps knows the folder"
    Assert-That (Test-Path $shortcut) "there is a shortcut on the desktop"
}

$setup = Join-Path $distDir $info.setup
Invoke-Silently $setup @("/S", "--no-launch")
Assert-Installed
Assert-That (-not (Get-ItemProperty $runKey).LumaClip) "LumaClip does not start with Windows unless somebody wants that"

New-Item -ItemType Directory -Force -Path (Split-Path -Parent $ownFile) | Out-Null
Set-Content -LiteralPath $ownFile -Value "mine"
$command = """$(Join-Path $folder 'LumaClip.exe')"" --minimized"
Set-ItemProperty $runKey -Name LumaClip -Value $command
Invoke-Silently $setup @("/S", "--no-launch")
Assert-Installed
Assert-That (Test-Path $ownFile) "an update leaves the user's files alone"
Assert-That ((Get-ItemProperty $runKey).LumaClip -eq $command) "an update keeps the choice to start with Windows"

Invoke-Silently (Join-Path $folder "LumaClipUninstaller.exe") @("--uninstall", "/S")
$left = Get-ChildItem -Force -LiteralPath $folder | ForEach-Object { $_.Name }
Assert-That ("$left" -eq "LumaClip") "only the user's files are left (there are $left)"
Assert-That (Test-Path $ownFile) "the uninstaller leaves the user's files alone"
Assert-That (-not (Test-Path $appsEntry)) "the entry in Settings > Apps is gone"
Assert-That (-not (Get-ItemProperty $runKey).LumaClip) "nothing starts with Windows any more"
Assert-That (-not (Test-Path $shortcut)) "the shortcut is gone"
Write-Host "Installed, updated and removed LumaClip $($info.version)."
