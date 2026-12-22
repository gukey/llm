# Portable installer / updater for the maintained Yak enhanced edition
# (gukey/llm, tags llm-yak-v*). It always resolves releases from the fork so
# an enhanced install is never replaced by an upstream official release.
#
#   powershell -ExecutionPolicy Bypass -File install-llm-yak.ps1
#
# Environment overrides:
#   $env:YAK_VERSION = "llm-yak-v0.7.0-4"  pin an enhanced release tag
#   $env:YAK_REPO = "gukey/llm"            override the fork repository
#   $env:YAK_INSTALL_DIR = "C:\bin"        install directory (default: ~\.local\bin)
#   $env:YAK_FORCE = "1"                   reinstall even when the tag is unchanged
#   $env:YAK_GH_PROXY = "1"                download via https://gh-proxy.com/ or a
#                                          custom prefix-style proxy URL
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$Repo = if ($env:YAK_REPO) { $env:YAK_REPO } else { "gukey/llm" }
$InstallDir = if ($env:YAK_INSTALL_DIR) { $env:YAK_INSTALL_DIR } else { "$env:USERPROFILE\.local\bin" }
$Force = $env:YAK_FORCE -eq "1"

$GhProxy = "$env:YAK_GH_PROXY"
if ($GhProxy -in @("1", "true", "yes")) { $GhProxy = "https://gh-proxy.com/" }
elseif ($GhProxy -notin @("", "0", "false")) {
    if ($GhProxy -notmatch '^[a-z][a-z0-9+.\-]*://') { $GhProxy = "https://$GhProxy" }
    $GhProxy = $GhProxy.TrimEnd("/") + "/"
} else { $GhProxy = "" }
function GhUrl([string]$Url) { "$GhProxy$Url" }

if ($env:PROCESSOR_ARCHITECTURE -ne "AMD64") {
    Write-Error "unsupported architecture $($env:PROCESSOR_ARCHITECTURE) (only x86_64 builds exist today)"
}

function Resolve-EnhancedTag {
    if ($env:YAK_VERSION) { return $env:YAK_VERSION }
    $releases = Invoke-RestMethod (GhUrl "https://api.github.com/repos/$Repo/releases?per_page=30")
    foreach ($release in $releases) {
        if ($release.draft -or $release.prerelease) { continue }
        if ($release.tag_name -like "llm-yak-v*") { return $release.tag_name }
    }
    Write-Error "could not find a stable llm-yak-v* release in $Repo (set `$env:YAK_VERSION to pin)"
}

$Version = Resolve-EnhancedTag
if ($Version -notlike "llm-yak-v*") {
    Write-Error "refusing non-enhanced tag '$Version': this updater only installs llm-yak-v* releases"
}

$Base = GhUrl "https://github.com/$Repo/releases/download/$Version"
$VersionFile = Join-Path $InstallDir "yak.version"

if ((Test-Path $VersionFile) -and -not $Force) {
    $oldTag = (Get-Content $VersionFile -Raw).Trim()
    if ($oldTag -eq $Version) {
        Write-Host "==> already $Version at $InstallDir\yak.exe (up to date; YAK_FORCE=1 reinstalls)"
        return
    }
    if ($oldTag) { Write-Host "==> updating $oldTag -> $Version" }
}

$tmp = New-Item -ItemType Directory -Force -Path (Join-Path $env:TEMP ([System.IO.Path]::GetRandomFileName()))
try {
    Write-Host "==> downloading $Base/yak.exe"
    Invoke-WebRequest "$Base/yak.exe" -OutFile "$tmp\yak.exe"
    Invoke-WebRequest "$Base/yak.exe.sha256" -OutFile "$tmp\yak.exe.sha256"

    Write-Host "==> verifying sha256"
    $expected = (Get-Content "$tmp\yak.exe.sha256" -Raw).Trim() -split '\s+' | Select-Object -First 1
    $actual = (Get-FileHash "$tmp\yak.exe" -Algorithm SHA256).Hash.ToLower()
    if ($expected.ToLower() -ne $actual) { Write-Error "checksum mismatch — try again" }

    $reported = (& "$tmp\yak.exe" --version) -replace '^yak, version (.*)$', '$1'
    Write-Host "==> installing $Version (upstream base $reported) to $InstallDir"
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Move-Item -Force "$tmp\yak.exe" "$InstallDir\yak.exe"
    Set-Content -Path $VersionFile -Value $Version -Encoding ASCII

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath -notlike "*$InstallDir*") {
        [Environment]::SetEnvironmentVariable("Path", "$userPath;$InstallDir", "User")
        Write-Host "==> added $InstallDir to the user PATH (restart your terminal to pick it up)"
    }
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

& "$InstallDir\yak.exe" --version
Write-Host "==> enhanced edition $Version installed (updates default to $Repo, never upstream official releases)"
