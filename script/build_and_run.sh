#!/bin/bash
# Build the development bundle and open a folder or pass other arguments to ArkeX.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin ]]; then
    echo "Building ArkeX.app requires macOS." >&2
    exit 1
fi
channel=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}
cargo "+$channel" build --locked -p arke-app --bin arkex
metadata=$(cargo "+$channel" metadata --locked --no-deps --format-version 1)
target_dir=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<< "$metadata")
version=$(python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "arke-app"))' <<< "$metadata")
bundle="$target_dir/debug/ArkeX.app"
mkdir -p "$bundle/Contents/MacOS"
install -m 755 "$target_dir/debug/arkex" "$bundle/Contents/MacOS/arkex"
cat > "$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.arkex.app</string>
<key>CFBundleName</key><string>ArkeX</string>
<key>CFBundleDisplayName</key><string>ArkeX</string>
<key>CFBundleExecutable</key><string>arkex</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>NSPrincipalClass</key><string>NSApplication</string>
</dict></plist>
PLIST
plutil -lint "$bundle/Contents/Info.plist"
if [[ ${1:-} == --build-only ]]; then exit 0; fi
open -n "$bundle" --args "$@"
