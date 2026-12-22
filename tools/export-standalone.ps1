[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Place,

    [Parameter(Position = 1)]
    [string]$OutputDir
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$placePath = (Resolve-Path -LiteralPath $Place).Path
$extension = [IO.Path]::GetExtension($placePath).ToLowerInvariant()
if ($extension -notin @(".rbxl", ".rbxlx")) {
    throw "Expected a .rbxl or .rbxlx place file, got: $extension"
}

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path (Get-Location) (([IO.Path]::GetFileNameWithoutExtension($placePath)) + "-standalone")
} elseif (-not [IO.Path]::IsPathRooted($OutputDir)) {
    $OutputDir = Join-Path (Get-Location) $OutputDir
}
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$outputPath = (Resolve-Path -LiteralPath $OutputDir).Path
$studioDir = Join-Path $outputPath "studio"
$cacheDir = Join-Path $outputPath "cache"
$placeName = "place$extension"

Push-Location $repoRoot
try {
    Write-Host "Building rustudio, rustudio-player and the offline asset collector..."
    & cargo build --locked --release -p rustudio -p rustudio-player
    if ($LASTEXITCODE -ne 0) {
        throw "Cargo build failed with exit code $LASTEXITCODE"
    }
}
finally {
    Pop-Location
}

$targetDir = if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
    Join-Path $repoRoot "target"
} elseif ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) {
    $env:CARGO_TARGET_DIR
} else {
    Join-Path $repoRoot $env:CARGO_TARGET_DIR
}
$releaseDir = Join-Path $targetDir "release"
$editorExe = Join-Path $releaseDir "rustudio.exe"
$playerExe = Join-Path $releaseDir "rustudio-player.exe"
$assetTool = Join-Path $releaseDir "rustudio-offline-assets.exe"

foreach ($binary in @($editorExe, $playerExe, $assetTool)) {
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "Required build output not found: $binary"
    }
}

Remove-Item -LiteralPath $studioDir, $cacheDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $studioDir, $cacheDir | Out-Null
Copy-Item -LiteralPath $placePath -Destination (Join-Path $outputPath $placeName) -Force

Write-Host "Downloading Roblox Studio built-in content into the bundle..."
$previousStudioDownloadDir = $env:RUSTUDIO_STUDIO_DOWNLOAD_DIR
try {
    $env:RUSTUDIO_STUDIO_DOWNLOAD_DIR = $studioDir
    & $editorExe --install-studio-content
    if ($LASTEXITCODE -ne 0) {
        throw "Studio content installation failed with exit code $LASTEXITCODE"
    }
}
finally {
    if ($null -eq $previousStudioDownloadDir) {
        Remove-Item Env:RUSTUDIO_STUDIO_DOWNLOAD_DIR -ErrorAction SilentlyContinue
    } else {
        $env:RUSTUDIO_STUDIO_DOWNLOAD_DIR = $previousStudioDownloadDir
    }
}

if (-not (Test-Path -LiteralPath (Join-Path $studioDir ".rustudio-studio-version") -PathType Leaf)) {
    throw "Studio content install did not produce a complete content marker."
}
if (-not (Test-Path -LiteralPath (Join-Path $studioDir "ExtraContent\scripts\PlayerScripts") -PathType Container)) {
    throw "Studio PlayerScripts are missing; refusing to create a partial offline bundle."
}
if (-not (Test-Path -LiteralPath (Join-Path $studioDir "content\fonts\families") -PathType Container)) {
    throw "Studio font metadata is missing; refusing to create a partial offline bundle."
}

Write-Host "Resolving static assets referenced by the place and bundled Lua scripts..."
& $assetTool $placePath $cacheDir $studioDir
if ($LASTEXITCODE -ne 0) {
    throw "Offline asset collection failed with exit code $LASTEXITCODE"
}

Copy-Item -LiteralPath $playerExe -Destination (Join-Path $outputPath "rustudio-player.exe") -Force
foreach ($file in @("LICENSE", "CREDITS.md")) {
    $source = Join-Path $repoRoot $file
    if (Test-Path -LiteralPath $source -PathType Leaf) {
        Copy-Item -LiteralPath $source -Destination $outputPath -Force
    }
}

$launcher = @"
@echo off
set "HERE=%~dp0"
set "RUSTUDIO_STUDIO_DIR=%HERE%studio"
set "RUSTUDIO_STUDIO_DOWNLOAD_DIR=%HERE%studio"
set "RUSTUDIO_CONTENT_DIR=%HERE%studio\content"
set "RUSTUDIO_CACHE_DIR=%HERE%cache"
set "RUSTUDIO_OFFLINE="
set "RUSTUDIO_NO_SESSION="
set "RUSTUDIO_NO_STUDIO_FETCH=1"
set "RUSTUDIO_NO_UPDATE_CHECK=1"
"%HERE%rustudio-player.exe" "%HERE%$placeName" %*
"@
Set-Content -LiteralPath (Join-Path $outputPath "run.cmd") -Value $launcher -Encoding ASCII

$offlineLauncher = @"
@echo off
set "HERE=%~dp0"
set "RUSTUDIO_STUDIO_DIR=%HERE%studio"
set "RUSTUDIO_STUDIO_DOWNLOAD_DIR=%HERE%studio"
set "RUSTUDIO_CONTENT_DIR=%HERE%studio\content"
set "RUSTUDIO_CACHE_DIR=%HERE%cache"
set "RUSTUDIO_OFFLINE=1"
set "RUSTUDIO_NO_STUDIO_FETCH=1"
set "RUSTUDIO_NO_SESSION=1"
set "RUSTUDIO_NO_UPDATE_CHECK=1"
"%HERE%rustudio-player.exe" "%HERE%$placeName" %*
"@
Set-Content -LiteralPath (Join-Path $outputPath "run-offline.cmd") -Value $offlineLauncher -Encoding ASCII

$readme = @'
Standalone rustudio player export

Run run.cmd for online-capable play. When internet is available, the player
can request Roblox assets, avatar descriptions and thumbnails at runtime.
It may restore an account already saved on this computer; no credentials are
copied into this game folder.

Run run-offline.cmd for strict offline play. It uses only the place, bundled
Studio content and local cache, and does not restore a Roblox session or
request network assets. Features that need Roblox web services will not work
offline unless their data was already bundled.

This bundle contains the player, place file, built-in Studio content and all
statically discovered assets successfully retrieved during export.
Dynamic asset IDs and external web API dependencies cannot be fully detected
or bundled. Online mode may retrieve some at runtime; offline mode cannot.
Test run-offline with the network disconnected before distributing an offline
build. Roblox-owned content is downloaded at build time; redistribute it only
when you have the rights and Roblox's terms permit it. No Roblox content files
are committed to this repository.

Source code: https://github.com/lowrezstorage-pixel/rustudio
License: GPL-3.0-only. See the included LICENSE and CREDITS.md files.
'@
if (Test-Path -LiteralPath (Join-Path $outputPath "MISSING_ASSETS.txt")) {
    $readme += "`r`nSome referenced assets could not be fetched. See MISSING_ASSETS.txt for details.`r`n"
}
Set-Content -LiteralPath (Join-Path $outputPath "README.txt") -Value $readme -Encoding UTF8

Write-Host "Standalone player exported to: $outputPath"
Write-Host "Use run.cmd for online play, or run-offline.cmd for strict offline play."
