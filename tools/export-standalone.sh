#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: $0 PLACE.rbxl|PLACE.rbxlx [OUTPUT_DIR]" >&2
    echo "Builds a standalone player for the current host and packages the place." >&2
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

echo "Building rustudio-player (current platform)…"
(cd "$repo_root" && cargo build --locked --release -p rustudio-player)

target_dir=${CARGO_TARGET_DIR:-"$repo_root/target"}
[[ "$target_dir" = /* ]] || target_dir="$repo_root/$target_dir"
player_bin="$target_dir/release/rustudio-player"
if [[ -f "$player_bin.exe" ]]; then
    player_bin="$player_bin.exe"
    player_name="rustudio-player.exe"
elif [[ -f "$player_bin" ]]; then
    player_name="rustudio-player"
else
    echo "Player binary not found under $target_dir/release" >&2
    exit 1
fi

mkdir -p "$out"
cp "$player_bin" "$out/$player_name"
cp "$place" "$out/$place_name"
[[ ! -f "$repo_root/LICENSE" ]] || cp "$repo_root/LICENSE" "$out/LICENSE"
[[ ! -f "$repo_root/CREDITS.md" ]] || cp "$repo_root/CREDITS.md" "$out/CREDITS.md"

if [[ "$player_name" == *.exe ]]; then
    cat >"$out/run.cmd" <<EOF
@echo off
set "HERE=%~dp0"
"%HERE%$player_name" "%HERE%$place_name" %*
EOF
else
    cat >"$out/run.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
HERE=\$(cd "\$(dirname "\$0")" && pwd)
exec "\$HERE/$player_name" "\$HERE/$place_name" "\$@"
EOF
    chmod +x "$out/run.sh" "$out/$player_name"
fi

cat >"$out/README.txt" <<EOF
Standalone rustudio player export

Start the place with run.sh (Linux/macOS) or run.cmd (Windows).
This bundle contains the current-platform player binary and the place file.

On first launch, rustudio-player downloads the default Roblox Studio content
(including fonts and player scripts) from Roblox's official CDN if it is not
already installed on this machine. Cloud asset references may also need an
internet connection and the appropriate Roblox access.

Roblox Studio content and Roblox game assets are not redistributed in this
bundle. The player remains an independent project and is not affiliated with
Roblox Corporation.

Source code: https://github.com/rustudio-org/rustudio
License: GPL-3.0-only. See the included LICENSE and CREDITS.md files.
EOF

echo "Standalone player exported to: $out"
