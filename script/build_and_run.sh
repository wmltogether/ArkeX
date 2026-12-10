#!/bin/bash
# Build and restart the project-local development app.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "$(uname -s)" != Darwin ]]; then
    echo "Building ArkeX.app requires macOS." >&2
    exit 1
fi
channel=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
export CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0}
metadata=$(cargo "+$channel" metadata --locked --no-deps --format-version 1)
target_dir=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<< "$metadata")
version=$(python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "arke-app"))' <<< "$metadata")
if [[ ${ARKEX_DEV_RUN_LOCK_HELD:-} != "$target_dir" ]]; then
    mkdir -p "$target_dir"
    export ARKEX_DEV_RUN_LOCK_HELD="$target_dir"
    exec /usr/bin/lockf -k -t 60 "$target_dir/arkex-run.lock" /bin/bash ./script/build_and_run.sh "$@"
fi
cargo "+$channel" build --locked -p arke-app --bin arkex
bundle="$target_dir/debug/ArkeX.app"
if [[ ${1:-} != --build-only ]]; then
    /usr/bin/osascript -l JavaScript ./script/quit_development_app.js "$bundle"
fi
mkdir -p "$bundle/Contents/MacOS"
staged_binary=$(mktemp "$bundle/Contents/MacOS/.arkex.XXXXXXXX")
trap 'rm -f -- "$staged_binary"' EXIT
install -m 755 "$target_dir/debug/arkex" "$staged_binary"
mv -f "$staged_binary" "$bundle/Contents/MacOS/arkex"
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
/usr/bin/open "$bundle" --args "$@"
