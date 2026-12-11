#!/bin/bash
set -euo pipefail

app=$1
stage=$2
team=$3
identity=$4
source_dir=$(cd "$(dirname "$0")" && pwd)
group="$team.com.arkex.finder"

app_info="$app/Contents/Info.plist"
extension="$app/Contents/PlugIns/ArkeXFinderSync.appex"
extension_contents="$extension/Contents"
extension_info="$extension_contents/Info.plist"
mkdir -p "$extension_contents/MacOS" "$extension_contents/Resources"

architecture=$(xcrun lipo -archs "$app/Contents/MacOS/arkex")
case "$architecture" in
    arm64|x86_64) ;;
    *)
        echo "Finder Sync requires a single arm64 or x86_64 host executable." >&2
        exit 1
        ;;
esac
deployment_target=$(plutil -extract LSMinimumSystemVersion raw "$app_info")
sdk=$(xcrun --sdk macosx --show-sdk-path)
xcrun --sdk macosx swiftc \
    -sdk "$sdk" -target "$architecture-apple-macos$deployment_target" \
    -application-extension -parse-as-library -module-name ArkeXFinderSync \
    -module-cache-path "$stage/finder-swift-cache" -O \
    -framework FinderSync -framework AppKit -framework Foundation \
    -Xlinker -e -Xlinker _NSExtensionMain \
    -o "$extension_contents/MacOS/ArkeXFinderSync" "$source_dir/FinderSync.swift"

install -m 644 "$source_dir/Info.plist" "$extension_info"
cp -R "$source_dir/Resources/." "$extension_contents/Resources/"
plutil -replace LSMinimumSystemVersion -string "$deployment_target" "$extension_info"
for key in CFBundleVersion CFBundleShortVersionString; do
    version=$(plutil -extract "$key" raw "$app_info")
    plutil -insert "$key" -string "$version" "$extension_info"
done
plutil -insert ArkeXFinderApplicationGroup -string "$group" "$extension_info"
plutil -insert ArkeXFinderApplicationGroup -string "$group" "$app_info"

wake_type='{"CFBundleURLName":"com.arkex.app.finder-shelf","CFBundleURLSchemes":["arkex-finder-shelf"]}'
if plutil -extract CFBundleURLTypes json -o /dev/null "$app_info" 2>/dev/null; then
    plutil -insert CFBundleURLTypes.0 -json "$wake_type" "$app_info"
else
    plutil -insert CFBundleURLTypes -json "[$wake_type]" "$app_info"
fi
plutil -lint "$app_info" "$extension_info"

for component in FinderSync Host; do
    sed "s/__ARKEX_FINDER_APP_GROUP__/$group/g" "$source_dir/$component.entitlements" > "$stage/$component.entitlements"
done

sign_for_team() {
    local bundle=$1
    local entitlements=$2
    local signed_team
    /usr/bin/codesign --force --timestamp=none --options runtime --sign "$identity" --entitlements "$entitlements" "$bundle"
    signed_team=$(/usr/bin/codesign -dv "$bundle" 2>&1 | sed -n 's/^TeamIdentifier=//p')
    if [[ "$signed_team" != "$team" ]]; then
        echo "The Finder Sync signing identity does not match ARKEX_MACOS_FINDER_TEAM_ID." >&2
        exit 1
    fi
}

sign_for_team "$extension" "$stage/FinderSync.entitlements"
sign_for_team "$app" "$stage/Host.entitlements"
/usr/bin/codesign --verify --deep --strict "$app"
