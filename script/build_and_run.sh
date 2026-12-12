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
sign_identity=${ARKEX_MACOS_SIGN_IDENTITY:--}
finder_team=${ARKEX_MACOS_FINDER_TEAM_ID:-}
if [[ -n "$finder_team" ]]; then
    if [[ ! "$finder_team" =~ ^[A-Z0-9]{10}$ || "$sign_identity" == "-" ]]; then
        echo "Finder Sync requires a 10-character ARKEX_MACOS_FINDER_TEAM_ID and an Apple-issued ARKEX_MACOS_SIGN_IDENTITY." >&2
        exit 1
    fi
fi
metadata=$(cargo "+$channel" metadata --locked --no-deps --format-version 1)
target_dir=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])' <<< "$metadata")
version=$(python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "arke-app"))' <<< "$metadata")
if [[ ${ARKEX_DEV_RUN_LOCK_HELD:-} != "$target_dir" ]]; then
    mkdir -p "$target_dir"
    export ARKEX_DEV_RUN_LOCK_HELD="$target_dir"
    exec /usr/bin/lockf -k -t 60 "$target_dir/arkex-run.lock" /bin/bash ./script/build_and_run.sh "$@"
fi
source_plist=script/macos/Info.plist
deployment_target=$(plutil -extract LSMinimumSystemVersion raw "$source_plist")
export MACOSX_DEPLOYMENT_TARGET="$deployment_target"
cargo "+$channel" run --locked -q -p xtask -- gpui-patches prepare-apple
cargo "+$channel" build --locked -p arke-app --bin arkex
bundle="$target_dir/debug/ArkeX.app"
stage=$(mktemp -d "$target_dir/debug/.arkex-bundle.XXXXXXXX")
previous="$stage/previous.app"
cleanup() {
    if [[ -d "$previous" && ! -e "$bundle" ]]; then
        mv "$previous" "$bundle" || return
    fi
    rm -rf -- "$stage"
}
trap cleanup EXIT
staged_bundle="$stage/ArkeX.app"
contents="$staged_bundle/Contents"
plist="$contents/Info.plist"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$target_dir/debug/arkex" "$contents/MacOS/arkex"
install -m 644 "$source_plist" "$plist"
launch_agents="$contents/Library/LaunchAgents"
mkdir -p "$launch_agents"
install -m 644 script/macos/com.arkex.app.indexd.plist "$launch_agents/com.arkex.app.indexd.plist"
plutil -lint "$launch_agents/com.arkex.app.indexd.plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -lint "$plist"
icon=$(plutil -extract CFBundleIconFile raw "$plist")
install -m 644 "crates/app/assets/brand/$icon" "$contents/Resources/$icon"
if [[ -n "$finder_team" ]]; then
    /bin/bash script/macos/finder-sync/build.sh "$staged_bundle" "$stage" "$finder_team" "$sign_identity"
else
    /usr/bin/codesign --force --timestamp=none --sign "$sign_identity" "$staged_bundle"
fi
if [[ ${1:-} != --build-only ]]; then
    /usr/bin/osascript -l JavaScript ./script/quit_development_app.js "$bundle"
fi
if [[ -d "$bundle" ]]; then
    mv "$bundle" "$previous"
fi
mv "$staged_bundle" "$bundle"
if [[ ${1:-} == --build-only ]]; then exit 0; fi
/usr/bin/open "$bundle" --args "$@"
