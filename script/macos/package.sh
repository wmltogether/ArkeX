#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ $(uname -s) != Darwin || $# != 2 ]]; then
    echo "Usage on macOS: $0 <version> <stable|rc|nightly>" >&2
    exit 1
fi
version=$1
channel=$2
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+|-nightly\.[0-9]+(\.[0-9]+)?)?$ ]]
case "$channel:$version" in
    stable:*-* | rc:*-nightly.* | nightly:*-rc.*) exit 1 ;;
    stable:* | rc:*-rc.* | nightly:*-nightly.*) ;;
    *) echo "The version must match the release channel." >&2; exit 1 ;;
esac
case $(uname -m) in
    arm64) arch=arm64 ;;
    x86_64) arch=x64 ;;
    *) echo "Unsupported macOS architecture." >&2; exit 1 ;;
esac
toolchain=$(sed -n 's/^channel = "\([^"]*\)"/\1/p' rust-toolchain.toml)
target_dir=$(cargo "+$toolchain" metadata --locked --no-deps --format-version 1 | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
export MACOSX_DEPLOYMENT_TARGET
MACOSX_DEPLOYMENT_TARGET=$(plutil -extract LSMinimumSystemVersion raw script/macos/Info.plist)
export ARKE_VERSION="$version" ARKE_CHANNEL="$channel"
export ARKE_COMMIT
ARKE_COMMIT=$(git rev-parse --short=8 HEAD)
cargo "+$toolchain" run --locked -q -p xtask -- gpui-patches prepare-apple
cargo "+$toolchain" build --locked --release -p arke-app --bin arkex
cargo "+$toolchain" build --locked --release -p arkex-plugin-archiver
stage=$(mktemp -d "$target_dir/.arkex-dmg.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/root"
ARKEX_MACOS_SIGN_IDENTITY=- ARKEX_MACOS_FINDER_TEAM_ID= \
    ./script/macos/bundle.sh "$target_dir/release/arkex" "$stage/root/ArkeX.app" "$version"
ln -s /Applications "$stage/root/Applications"
mkdir -p dist
name="arkex-$version-macos-$arch.dmg"
if diskutil image create from --help >/dev/null 2>&1; then
    diskutil image create from --volumeName ArkeX --format UDZO "$stage/root" "$stage/$name"
else
    hdiutil create -volname ArkeX -srcfolder "$stage/root" -fs HFS+ -format UDZO "$stage/$name"
fi
./script/macos/verify-dmg.sh "$stage/$name" "$version" "$arch"
mv -f "$stage/$name" "dist/$name"
(cd dist && shasum -a 256 "$name" > "$name.sha256")
install -m 644 THIRD_PARTY_LICENSES.md dist/THIRD_PARTY_LICENSES.md
