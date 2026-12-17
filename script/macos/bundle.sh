#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ $(uname -s) != Darwin || $# != 3 ]]; then
    echo "Usage on macOS: $0 <executable> <new-app-bundle> <version>" >&2
    exit 1
fi
executable=$1
bundle=$2
version=${3%%-*}
[[ -x "$executable" && ! -e "$bundle" && "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
identity=${ARKEX_MACOS_SIGN_IDENTITY:--}
team=${ARKEX_MACOS_FINDER_TEAM_ID:-}
if [[ -n "$team" && ( ! "$team" =~ ^[A-Z0-9]{10}$ || "$identity" == - ) ]]; then
    echo "Finder Sync requires an Apple-issued signing identity and its 10-character team ID." >&2
    exit 1
fi
contents="$bundle/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources" "$contents/Library/LaunchAgents"
install -m 755 "$executable" "$contents/MacOS/arkex"
plugin="$(dirname "$executable")/libarkex_plugin_archiver.dylib"
if [[ ! -f "$plugin" ]]; then
    echo "bundle.sh: no $plugin (cargo build -p arkex-plugin-archiver)" >&2
    exit 1
fi
mkdir -p "$contents/Resources/Extensions"
install -m 755 "$plugin" "$contents/Resources/Extensions/libarkex_plugin_archiver.dylib"
install -m 644 script/macos/Info.plist "$contents/Info.plist"
plutil -insert CFBundleVersion -string "$version" "$contents/Info.plist"
plutil -insert CFBundleShortVersionString -string "$version" "$contents/Info.plist"
plutil -lint "$contents/Info.plist"
agent="$contents/Library/LaunchAgents/com.arkex.app.indexd.plist"
install -m 644 script/macos/com.arkex.app.indexd.plist "$agent"
plutil -lint "$agent"
icon=$(plutil -extract CFBundleIconFile raw "$contents/Info.plist")
sdk=$(xcrun --sdk macosx --show-sdk-version)
if (( ${sdk%%.*} >= 26 )); then
    name=${icon%.icns}
    minimum=$(plutil -extract LSMinimumSystemVersion raw "$contents/Info.plist")
    xcrun actool "crates/app/assets/brand/$name.icon" --app-icon "$name" \
        --platform macosx --target-device mac --minimum-deployment-target "$minimum" \
        --compile "$contents/Resources" --output-partial-info-plist "$contents/icon.plist" \
        --output-format human-readable-text --warnings --errors
    icon_name=$(plutil -extract CFBundleIconName raw "$contents/icon.plist")
    plutil -insert CFBundleIconName -string "$icon_name" "$contents/Info.plist"
    rm "$contents/icon.plist"
    test -s "$contents/Resources/Assets.car"
else
    install -m 644 "crates/app/assets/brand/$icon" "$contents/Resources/$icon"
fi
test -s "$contents/Resources/$icon"
if [[ -n "$team" ]]; then
    /bin/bash script/macos/finder-sync/build.sh "$bundle" "$(dirname "$bundle")" "$team" "$identity"
else
    codesign --force --timestamp=none --sign "$identity" "$bundle"
fi
codesign --verify --deep --strict "$bundle"
