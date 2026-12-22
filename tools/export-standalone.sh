#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 PLACE.rbxl|PLACE.rbxlx [OUTPUT_DIR]" >&2
    echo "Builds an offline standalone player bundle for the current host." >&2
    exit 2
}

[[ $# -ge 1 && $# -le 2 ]] || usage
place=$1
[[ -f "$place" ]] || { echo "Place file not found: $place" >&2; exit 1; }

ext=${place##*.}
ext=$(printf '%s' "$ext" | tr '[:upper:]' '[:lower:]')
case "$ext" in
    rbxl|rbxlx) ;;
    *) echo "Expected a .rbxl or .rbxlx place file, got: $place" >&2; exit 2 ;;
esac

repo_root=$(cd "$(dirname "$0")/.." && pwd)
[[ "$place" = /* ]] || place="$PWD/$place"
out=${2:-"$PWD/$(basename "${place%.*}")-standalone"}
[[ "$out" = /* ]] || out="$PWD/$out"
place_name="place.$ext"

command -v cargo >/dev/null 2>&1 || {
    echo "Rust/Cargo is required. Install Rust and try again." >&2
    exit 1
}

echo "Building rustudio, rustudio-player and the offline asset collector…"
(cd "$repo_root" && cargo build --locked --release -p rustudio -p rustudio-player)

target_dir=${CARGO_TARGET_DIR:-"$repo_root/target"}
[[ "$target_dir" = /* ]] || target_dir="$repo_root/$target_dir"
release_dir="$target_dir/release"

editor_bin="$release_dir/rustudio"
player_bin="$release_dir/rustudio-player"
asset_tool="$release_dir/rustudio-offline-assets"
player_name="rustudio-player"
if [[ -f "$player_bin.exe" ]]; then
    editor_bin="$editor_bin.exe"
    player_bin="$player_bin.exe"
    asset_tool="$asset_tool.exe"
    player_name="rustudio-player.exe"
fi
for binary in "$editor_bin" "$player_bin" "$asset_tool"; do
    [[ -f "$binary" ]] || { echo "Required build output not found: $binary" >&2; exit 1; }
done

mkdir -p "$out"
rm -rf "$out/studio" "$out/cache"
mkdir -p "$out/studio" "$out/cache"
cp "$place" "$out/$place_name"

echo "Downloading Roblox Studio's required built-in content into the bundle…"
RUSTUDIO_STUDIO_DOWNLOAD_DIR="$out/studio" "$editor_bin" --install-studio-content
[[ -f "$out/studio/.rustudio-studio-version" ]] || {
    echo "Studio content install did not produce a complete content marker." >&2
    exit 1
}
[[ -d "$out/studio/ExtraContent/scripts/PlayerScripts" ]] || {
    echo "Studio PlayerScripts are missing; refusing to create a partial offline bundle." >&2
    exit 1
}
[[ -d "$out/studio/content/fonts/families" ]] || {
    echo "Studio font metadata is missing; refusing to create a partial offline bundle." >&2
    exit 1
}

echo "Resolving static assets referenced by the place and bundled Lua scripts…"
"$asset_tool" "$place" "$out/cache" "$out/studio"

cp "$player_bin" "$out/$player_name"
[[ ! -f "$repo_root/LICENSE" ]] || cp "$repo_root/LICENSE" "$out/LICENSE"
[[ ! -f "$repo_root/CREDITS.md" ]] || cp "$repo_root/CREDITS.md" "$out/CREDITS.md"

if [[ "$player_name" == *.exe ]]; then
    cat >"$out/run.cmd" <<EOF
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
"%HERE%$player_name" "%HERE%$place_name" %*
EOF
    cat >"$out/run-offline.cmd" <<EOF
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
"%HERE%$player_name" "%HERE%$place_name" %*
EOF
else
    cat >"$out/run.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
HERE=\$(cd "\$(dirname "\$0")" && pwd)
export RUSTUDIO_STUDIO_DIR="\$HERE/studio"
export RUSTUDIO_STUDIO_DOWNLOAD_DIR="\$HERE/studio"
export RUSTUDIO_CONTENT_DIR="\$HERE/studio/content"
export RUSTUDIO_CACHE_DIR="\$HERE/cache"
unset RUSTUDIO_OFFLINE RUSTUDIO_NO_SESSION
export RUSTUDIO_NO_STUDIO_FETCH=1
export RUSTUDIO_NO_UPDATE_CHECK=1
exec "\$HERE/$player_name" "\$HERE/$place_name" "\$@"
EOF
    cat >"$out/run-offline.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
HERE=\$(cd "\$(dirname "\$0")" && pwd)
export RUSTUDIO_STUDIO_DIR="\$HERE/studio"
export RUSTUDIO_STUDIO_DOWNLOAD_DIR="\$HERE/studio"
export RUSTUDIO_CONTENT_DIR="\$HERE/studio/content"
export RUSTUDIO_CACHE_DIR="\$HERE/cache"
export RUSTUDIO_OFFLINE=1
export RUSTUDIO_NO_STUDIO_FETCH=1
export RUSTUDIO_NO_SESSION=1
export RUSTUDIO_NO_UPDATE_CHECK=1
exec "\$HERE/$player_name" "\$HERE/$place_name" "\$@"
EOF
    chmod +x "$out/run.sh" "$out/run-offline.sh" "$out/$player_name"
fi

cat >"$out/README.txt" <<EOF
Standalone rustudio player export

Run run.cmd (Windows) or run.sh (Linux/macOS) for online-capable play.
When internet is available, the player can request Roblox assets, avatar
descriptions and thumbnails at runtime. It may restore an account already
saved on this computer; no credentials are copied into this game folder.

Run run-offline.cmd or run-offline.sh for strict offline play. It uses only
the place, bundled Studio content and local cache, and does not restore a
Roblox session or request network assets. Features that need Roblox web
services will not work offline unless their data was already bundled.

This bundle contains the player, place file, built-in Studio content and all
statically discovered assets successfully retrieved during export.
EOF
if [[ -f "$out/MISSING_ASSETS.txt" ]]; then
    cat "$out/MISSING_ASSETS.txt" >>"$out/README.txt"
fi
cat >>"$out/README.txt" <<EOF

Dynamic asset IDs and external web API dependencies cannot be fully detected
or bundled. Online mode may retrieve some at runtime; offline mode cannot.
Test run-offline with the network disconnected before distributing an offline
build. Roblox-owned content is downloaded at build time; redistribute it only
when you have the rights and Roblox's terms permit it. No Roblox content files
are committed to this repository.

Source code: https://github.com/lowrezstorage-pixel/rustudio
License: GPL-3.0-only. See the included LICENSE and CREDITS.md files.
EOF

echo "Standalone player exported to: $out"
echo "Use run.sh/run.cmd for online play, or run-offline.sh/run-offline.cmd for strict offline play."
