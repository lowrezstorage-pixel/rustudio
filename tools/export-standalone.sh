#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 PLACE.rbxl|PLACE.rbxlx [OUTPUT_FILE]" >&2
    echo "Builds a single self-contained player executable for the current host." >&2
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
if [[ $# -eq 2 ]]; then
    out=$2
else
    name=$(basename "${place%.*}")
    out="$PWD/$name"
fi
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) [[ "$out" == *.exe ]] || out="$out.exe" ;;
esac
[[ "$out" = /* ]] || out="$PWD/$out"
out_dir=$(dirname "$out")
mkdir -p "$out_dir"
[[ ! -e "$out" ]] || { echo "Output already exists: $out" >&2; exit 1; }

command -v cargo >/dev/null 2>&1 || {
    echo "Rust/Cargo is required. Install Rust and try again." >&2
    exit 1
}

echo "Building rustudio, player, asset collector and contained packer…"
(cd "$repo_root" && cargo build --locked --release -p rustudio -p rustudio-player)

target_dir=${CARGO_TARGET_DIR:-"$repo_root/target"}
[[ "$target_dir" = /* ]] || target_dir="$repo_root/$target_dir"
release_dir="$target_dir/release"

editor_bin="$release_dir/rustudio"
player_bin="$release_dir/rustudio-player"
asset_tool="$release_dir/rustudio-offline-assets"
pack_tool="$release_dir/rustudio-contained-pack"
if [[ -f "$player_bin.exe" ]]; then
    editor_bin="$editor_bin.exe"
    player_bin="$player_bin.exe"
    asset_tool="$asset_tool.exe"
    pack_tool="$pack_tool.exe"
fi
for binary in "$editor_bin" "$player_bin" "$asset_tool" "$pack_tool"; do
    [[ -f "$binary" ]] || { echo "Required build output not found: $binary" >&2; exit 1; }
done

stage=$(mktemp -d "$out_dir/.rustudio-contained-stage.XXXXXXXX")
packed_tmp="$out.tmp.$$"
cleanup() {
    rm -rf "$stage"
    rm -f "$packed_tmp"
}
trap cleanup EXIT

mkdir -p "$stage/studio" "$stage/cache/assets" "$stage/cache/thumbs"
cp "$place" "$stage/place.$ext"
# Guarantee the cache directory survives archive extraction even when the
# place references only built-in Studio content.
printf 'rustudio-contained-cache' >"$stage/cache/.rustudio-cache"

echo "Downloading Roblox Studio built-in content into the bundle…"
RUSTUDIO_STUDIO_DOWNLOAD_DIR="$stage/studio" "$editor_bin" --install-studio-content
[[ -f "$stage/studio/.rustudio-studio-version" ]] || {
    echo "Studio content install did not produce a complete content marker." >&2
    exit 1
}
[[ -d "$stage/studio/ExtraContent/scripts/PlayerScripts" ]] || {
    echo "Studio PlayerScripts are missing; refusing to create an incomplete executable." >&2
    exit 1
}
[[ -d "$stage/studio/content/fonts/families" ]] || {
    echo "Studio font metadata is missing; refusing to create an incomplete executable." >&2
    exit 1
}

echo "Collecting assets and nested model textures…"
"$asset_tool" "$place" "$stage/cache" "$stage/studio"

[[ ! -f "$repo_root/LICENSE" ]] || cp "$repo_root/LICENSE" "$stage/LICENSE"
[[ ! -f "$repo_root/CREDITS.md" ]] || cp "$repo_root/CREDITS.md" "$stage/CREDITS.md"

cat >"$stage/README.txt" <<'EOF'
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
EOF

if [[ -f "$stage/MISSING_ASSETS.txt" ]]; then
    printf '\\nSome references could not be retrieved during export. See the embedded MISSING_ASSETS.txt.\\n' >>"$stage/README.txt"
fi

echo "Packing the place, player, Studio content and cache into one executable…"
"$pack_tool" "$player_bin" "$stage" "$packed_tmp"
chmod +x "$packed_tmp"
mv "$packed_tmp" "$out"

echo "Self-contained standalone game created: $out"
if [[ -f "$stage/MISSING_ASSETS.txt" ]]; then
    echo "Some references could not be retrieved at build time; the report is embedded inside the executable."
fi
