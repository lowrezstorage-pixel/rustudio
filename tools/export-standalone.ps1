[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Place,

    [Parameter(Position = 1)]
    [string]$OutputFile
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$placePath = (Resolve-Path -LiteralPath $Place).Path
$extension = [IO.Path]::GetExtension($placePath).ToLowerInvariant()
if ($extension -notin @(".rbxl", ".rbxlx")) {
    throw "Expected a .rbxl or .rbxlx place file, got: $extension"
}

if ([string]::IsNullOrWhiteSpace($OutputFile)) {
    $OutputFile = Join-Path (Get-Location) (([IO.Path]::GetFileNameWithoutExtension($placePath)) + ".exe")
} elseif (-not [IO.Path]::IsPathRooted($OutputFile)) {
    $OutputFile = Join-Path (Get-Location) $OutputFile
}
$outputPath = [IO.Path]::GetFullPath($OutputFile)
if ([IO.Path]::GetExtension($outputPath) -ne ".exe") {
    $outputPath = [IO.Path]::ChangeExtension($outputPath, ".exe")
}
if (Test-Path -LiteralPath $outputPath) {
    throw "Output already exists: $outputPath"
}

$outputDir = Split-Path -Parent $outputPath
New-Item -ItemType Directory -Force -Path $outputDir | Out-Null
$stageDir = Join-Path $outputDir (".rustudio-contained-stage-" + [Guid]::NewGuid().ToString("N"))
$packedTemp = $outputPath + ".tmp-" + $PID
New-Item -ItemType Directory -Path $stageDir | Out-Null

try {
    Push-Location $repoRoot
    try {
        Write-Host "Building rustudio, player, asset collector and contained packer..."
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
    $packTool = Join-Path $releaseDir "rustudio-contained-pack.exe"

    foreach ($binary in @($editorExe, $playerExe, $assetTool, $packTool)) {
        if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
            throw "Required build output not found: $binary"
        }
    }

    $studioDir = Join-Path $stageDir "studio"
    $cacheDir = Join-Path $stageDir "cache"
    New-Item -ItemType Directory -Force -Path $studioDir, (Join-Path $cacheDir "assets"), (Join-Path $cacheDir "thumbs") | Out-Null
    Copy-Item -LiteralPath $placePath -Destination (Join-Path $stageDir ("place" + $extension)) -Force
    Set-Content -LiteralPath (Join-Path $cacheDir ".rustudio-cache") -Value "rustudio-contained-cache" -NoNewline -Encoding ASCII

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
        throw "Studio PlayerScripts are missing; refusing to create an incomplete executable."
    }
    if (-not (Test-Path -LiteralPath (Join-Path $studioDir "content\fonts\families") -PathType Container)) {
        throw "Studio font metadata is missing; refusing to create an incomplete executable."
    }

    Write-Host "Collecting assets and nested model textures..."
    & $assetTool $placePath $cacheDir $studioDir
    if ($LASTEXITCODE -ne 0) {
        throw "Asset collection failed with exit code $LASTEXITCODE"
    }

    foreach ($file in @("LICENSE", "CREDITS.md")) {
        $source = Join-Path $repoRoot $file
        if (Test-Path -LiteralPath $source -PathType Leaf) {
            Copy-Item -LiteralPath $source -Destination $stageDir -Force
        }
    }

    $readme = @'
Contained rustudio standalone game

This single executable contains the game place, rustudio player, Roblox Studio
built-in content and all successfully retrieved static asset dependencies.
No extra files or folders are required beside the executable.

The runtime always checks the bundled/local cache first. When a dependency is
missing, it can request Roblox assets, thumbnails or avatar data online.
It may restore an account already saved on the computer running the game.
Credentials from the build computer are never copied into this executable.

Dynamic asset IDs and arbitrary external web APIs cannot be bundled reliably.
The executable extracts the embedded files to a temporary cache on first run.
Roblox-owned content is downloaded at build time; redistribute it only when
you have the rights and Roblox's terms permit it.

Source: https://github.com/lowrezstorage-pixel/rustudio
License: GPL-3.0-only. See LICENSE and CREDITS.md.
'@
    if (Test-Path -LiteralPath (Join-Path $stageDir "MISSING_ASSETS.txt")) {
        $readme += "`r`nSome references could not be retrieved during export. See the embedded MISSING_ASSETS.txt.`r`n"
    }
    Set-Content -LiteralPath (Join-Path $stageDir "README.txt") -Value $readme -Encoding UTF8

    Write-Host "Packing the place, player, Studio content and cache into one executable..."
    & $packTool $playerExe $stageDir $packedTemp
    if ($LASTEXITCODE -ne 0) {
        throw "Contained executable packing failed with exit code $LASTEXITCODE"
    }
    Move-Item -LiteralPath $packedTemp -Destination $outputPath
    Write-Host "Self-contained standalone game created: $outputPath"
    if (Test-Path -LiteralPath (Join-Path $stageDir "MISSING_ASSETS.txt")) {
        Write-Host "Some references could not be retrieved at build time; the report is embedded inside the executable."
    }
}
finally {
    Remove-Item -LiteralPath $packedTemp -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
}
