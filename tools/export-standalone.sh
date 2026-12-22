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
export RUSTUDIO_OFFLINE=1
export RUSTUDIO_NO_STUDIO_FETCH=1
export RUSTUDIO_NO_SESSION=1
export RUSTUDIO_NO_UPDATE_CHECK=1
exec "\$HERE/$player_name" "\$HERE/$place_name" "\$@"
EOF
    chmod +x "$out/run.sh" "$out/$player_name"
fi

cat >"$out/README.txt" <<EOF
Offline standalone rustudio player export

Start the game with run.cmd (Windows) or run.sh (Linux/macOS).
This bundle contains the player, place file, Roblox Studio built-in content,
and statically discovered Roblox assets and thumbnails in its local cache.

The launcher enables RUSTUDIO_OFFLINE=1 and points rustudio at the bundled
Studio content and cache. The player does not download missing Roblox assets,
thumbnails, fonts, scripts or other Studio content at runtime.

The exporter resolves asset references found in place properties, literal
rbxassetid:// and rbxthumb:// references in Lua source, and common numeric
require/LoadAsset/GetObjects calls. Assets that are private or unavailable
to this machine must already be in its local rustudio cache; otherwise export
fails rather than generating a knowingly incomplete package.

Asset IDs constructed dynamically at runtime, game scripts that call external
web APIs, and other dependencies not statically discoverable cannot be
automatically bundled. Such games may need changes to become fully offline.
Test the exported folder with the network disconnected before distributing it.

This export downloads Roblox-owned built-in content and referenced assets at
build time. Do not redistribute content unless you have the rights and Roblox's
terms permit it. No Roblox content files are committed to this repository.

Source code: https://github.com/lowrezstorage-pixel/rustudio
License: GPL-3.0-only. See the included LICENSE and CREDITS.md files.
EOF

echo "Offline standalone player exported to: $out"
echo "Disconnect the network and test $out/run.sh or $out/run.cmd before distribution."
