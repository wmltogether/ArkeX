#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ $(uname -s) != Darwin || $# != 3 ]]; then
    echo "Usage on macOS: $0 <image.dmg> <version> <arm64|x64>" >&2
    exit 1
fi
image=$1
version=$2
case $3 in arm64) arch=arm64 ;; x64) arch=x86_64 ;; *) exit 1 ;; esac
hdiutil verify "$image"
mount=$(mktemp -d "${TMPDIR:-/tmp}/arkex-dmg-check.XXXXXXXX")
mounted=false
cleanup() {
    if $mounted; then diskutil eject "$mount" || return; fi
    if [[ -d "$mount" ]]; then rmdir "$mount"; fi
}
trap cleanup EXIT
if diskutil image attach --help >/dev/null 2>&1; then
    diskutil image attach --readOnly --nobrowse --mountPoint "$mount" "$image"
else
    hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image"
fi
mounted=true
app="$mount/ArkeX.app"
plist="$app/Contents/Info.plist"
binary="$app/Contents/MacOS/arkex"
test "$(readlink "$mount/Applications")" = /Applications
test "$(plutil -extract CFBundleIdentifier raw "$plist")" = com.arkex.app
test "$(plutil -extract CFBundleShortVersionString raw "$plist")" = "${version%%-*}"
test "$(plutil -extract CFBundleVersion raw "$plist")" = "${version%%-*}"
test "$(plutil -extract LSMinimumSystemVersion raw "$plist")" = 13.0
test "$(plutil -extract LSApplicationCategoryType raw "$plist")" = public.app-category.developer-tools
test "$(lipo -archs "$binary")" = "$arch"
test "$(otool -l "$binary" | awk '$1 == "minos" { print $2 }')" = 13.0
icon=$(plutil -extract CFBundleIconFile raw "$plist")
test -s "$app/Contents/Resources/$icon"
plugin="$app/Contents/Resources/Extensions/libarkex_plugin_archiver.dylib"
test -x "$plugin"
test "$(lipo -archs "$plugin")" = "$arch"
test "$(otool -l "$plugin" | awk '$1 == "minos" { print $2 }')" = 13.0
case "$(otool -D "$plugin" | tail -n +2)" in
    @rpath/* | @loader_path/*) ;;
    *) echo "Extension library has an unbundled install name: $(otool -D "$plugin" | tail -n +2)" >&2; exit 1 ;;
esac
agent="$app/Contents/Library/LaunchAgents/com.arkex.app.indexd.plist"
test "$(plutil -extract Label raw "$agent")" = com.arkex.app.indexd
test "$(plutil -extract BundleProgram raw "$agent")" = Contents/MacOS/arkex
test "$(plutil -extract ProgramArguments.1 raw "$agent")" = --indexd
test "$(plutil -extract ProgramArguments.2 raw "$agent")" = run
codesign --verify --deep --strict "$app"
signature=$(codesign -d --verbose=4 "$app" 2>&1)
grep -F 'Signature=adhoc' <<< "$signature" >/dev/null
"$binary" --version | grep -F "$version"
while IFS= read -r library; do
    case "$library" in
        /System/Library/* | /usr/lib/*) ;;
        *) echo "Unbundled runtime dependency in $binary: $library" >&2; exit 1 ;;
    esac
done < <(otool -L "$binary" | tail -n +2 | awk '{ print $1 }')
while IFS= read -r library; do
    case "$library" in
        /System/Library/* | /usr/lib/*) ;;
        *) echo "Unbundled runtime dependency in $plugin: $library" >&2; exit 1 ;;
    esac
done < <(otool -L "$plugin" | tail -n +3 | awk '{ print $1 }')
