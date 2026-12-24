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
source_plist=script/macos/Info.plist
deployment_target=$(plutil -extract LSMinimumSystemVersion raw "$source_plist")
export MACOSX_DEPLOYMENT_TARGET="$deployment_target"
cargo "+$channel" run --locked -q -p xtask -- gpui-patches prepare-apple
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
# Snapshot this build's executable before waiting for the plugin build. A concurrent
# nextest/example build can otherwise replace target/debug/arkex with a test-support variant.
cargo "+$channel" build --locked -p arke-app --bin arkex --message-format=json-render-diagnostics |
    python3 -c '
import json, shutil, sys
captured = False
for line in sys.stdin:
    event = json.loads(line)
    if event.get("reason") != "compiler-artifact":
        continue
    name = event["target"]["name"]
    if name == "arke_ui" and "test-support" in event["features"]:
        sys.exit("Refusing to bundle test-support UI with simulated monitors")
    if name == "arkex" and event.get("executable"):
        shutil.copy2(event["executable"], sys.argv[1])
        captured = True
if not captured:
    sys.exit("Cargo did not produce the application executable")
' "$stage/arkex"
cargo "+$channel" build --locked -p arkex-plugin-archiver
install -m 755 "$target_dir/debug/libarkex_plugin_archiver.dylib" "$stage/libarkex_plugin_archiver.dylib"
staged_bundle="$stage/ArkeX.app"
./script/macos/bundle.sh "$stage/arkex" "$staged_bundle" "$version"
if [[ ${1:-} != --build-only ]]; then
    /usr/bin/osascript -l JavaScript ./script/quit_development_app.js "$bundle"
fi
if [[ -d "$bundle" ]]; then
    mv "$bundle" "$previous"
fi
mv "$staged_bundle" "$bundle"
if [[ ${1:-} == --build-only ]]; then exit 0; fi
# Launch this bundle even when the installed app has the same bundle identifier.
/usr/bin/open -n "$bundle" --args "$@"
