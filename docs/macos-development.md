# macOS development and acceptance

For dependencies and the normal build loop, see [Contributing](../CONTRIBUTING.md#macos).
Run native acceptance for the behavior changed; automated or compile-only checks do not
establish native runtime acceptance. Use disposable fixtures and record the OS and CPU tested.

The build script snapshots the executable from Cargo's artifact stream before building the
archive extension. Test and example builds can replace Cargo's top-level executable with a
`test-support` variant, whose popup monitors are simulated. Do not bundle that top-level file
manually or use such a variant for native UI acceptance. The script rejects UI test support.

## Signing and optional integration

The development bundle is ad hoc signed. Set `ARKEX_MACOS_SIGN_IDENTITY` to an Apple-issued
identity from your keychain when testing permissions across rebuilds. Developer ID signing and
notarization are required for normal Gatekeeper verification of distribution builds.

The optional search service is enabled from Settings › Search. If system approval is pending,
open Login Items and return to ArkeX to refresh its status. Unregister the service in ArkeX
before removing or moving a registered development bundle. Registration grants no additional
file access. See [system changes](system-changes.md#macos) for permissions and stored state.

For service fixtures, run `arkex-indexd run` under a disposable test user environment;
`arkex-indexd status` checks that user's IPC endpoint. Stop the foreground process with
SIGTERM or Ctrl+C. The app's `arkex --indexd run` and `arkex --indexd status` expose the same
backend without opening a window.

## Native UI acceptance

Inspect the affected UI in a real window on the supported OS versions. Check keyboard focus,
legible text, a single set of window controls and native menu materials with and without
Liquid Glass. Test the Solid preference and Reduce Transparency where material changes apply.
Open file and folder context menus, a submenu and a dropdown; dismiss and reopen with Shift+F10.
Verify actual pixels and placement inside the real display's work area, including panels that
extend beyond the main window. Accessibility nodes and AppKit visibility flags alone do not
establish that a panel is on the display.
For the system Liquid Glass strength control, compare the same frame and open menu over the same
backdrop. The frame's fixed readability scrim attenuates changes in the native material.
Follow the [design guide](design.md); keep observations in the task's verification record.

For Properties, verify the internal General, Permissions and Space segments separately from
file-manager document tabs. Check selected contrast, inset separators, arrow/Home/End navigation,
timestamp placement and permission drafts across page switches. Check both native material and
opaque fallbacks. Use an owned package fixture to verify native kind, bundle metadata and sizes
in both Properties and the preview pane. Rename it to an ordinary directory and back to verify
classification refresh. Metadata is collected off the UI thread through public URL/NSBundle APIs;
reading executable architectures must not load bundle code.
General facts and timestamps share one content-sized card. Try both resize edges and restored
wide saved geometry: macOS Properties starts at 680 points and stays within 620–800 points at
the active interface scale. Longer translated labels may wrap naturally without equal-height
column stretching.
Switch the application language between English, Simplified Chinese and French while Properties
and a preview remain open. Verify the date values as well as labels change, including returning
to the first language. The formatter cache must not retain the previous language. Native regional
format fixtures still cover system overrides, hour cycles and seconds. macOS 13 uses the public
legacy country-code accessor because its replacement requires macOS 14.

## Icon maintenance

Edit `crates/app/assets/brand/ArkeX.icon` in Icon Composer. The macOS bundle script
compiles the layered icon with the macOS 26 SDK or later. Older toolchains use
the checked-in ICNS. After editing the icon, refresh that fallback and the shared
PNG for the macOS About page and READMEs with Xcode 27:

```sh
brand=crates/app/assets/brand
ictool="$(xcode-select -p)/../Applications/Icon Composer.app/Contents/Executables/ictool"
"$ictool" "$brand/ArkeX.icon" --export-image --output-file "$brand/arkex-macos.png" \
    --platform macOS --rendition Default --width 256 --height 256 --scale 1 --design-generation 27
./script/build_and_run.sh --build-only
cp target/debug/ArkeX.app/Contents/Resources/ArkeX.icns "$brand/ArkeX.icns"
```

## MTP acceptance

Unlock an Android device and select File Transfer. Never replay a timed-out write: its outcome
may be unknown.

For read-only discovery and storage latency measurements, run:

```sh
cargo run --locked -p arke-platform --example mtp_latency --features test-support
```

It requires exactly one connected device, reports the selected transport and lists only its
storages. Direct USB is tried first. Exclusive-access failures trigger verified current-user
camera-service release and one immediate USB retry before falling back to ImageCaptureCore.
Other opening failures use ImageCaptureCore without releasing services. This takeover can
interrupt another application's camera import; it does not change persistent service settings.
When available, the native bridge enables the undocumented
`ICEnumerationPrioritizeTethering` session option to avoid starting its own media catalog.
Missing symbols retain ordinary session behavior; other clients can still delay requests.

Use virtual-device tests for ordinary verification. For an explicitly authorized connected
device, create a uniquely owned `Download/ArkeX-MTP-Test-<nonce>` directory containing
`mtp-test.txt`. Prepare local fixtures named `sample.mp4`, `sample.mp3`, `sample.txt`,
`sample.pdf`, `sample.png`, `sample.tga`, `sample.zip`, `sample.7z`, `large.bin` (over 8 MiB)
and `empty.txt`, then run:

```sh
ARKEX_MTP_TEST_FOLDER=ArkeX-MTP-Test-<nonce> \
ARKEX_MTP_LOCAL_FIXTURES=/absolute/path/to/owned/fixtures \
cargo run --locked -p arke-platform --example mtp_acceptance --features test-support
```

The example serves the framework's main-thread run loop, reports the actual transport,
round-trips each file byte for byte and deletes only its new child tree. A direct USB run does
not qualify the ImageCaptureCore fallback; exercise it separately with the USB interface held
by the system camera service. Remove the parent fixture separately after verifying ownership. Device-to-device
copies stage through local storage. Hotplug, multiple devices, files over 4 GiB, Intel and
the oldest supported macOS need separate physical acceptance.

The standalone native thumbnail regression uses owned fakes without opening a phone:

```sh
xcrun clang -fobjc-arc -fblocks -Wall -Werror -framework Foundation -framework ImageCaptureCore \
  -o /tmp/arkex-ic-thumbnail-test crates/platform/tests/image_capture_thumbnail.m
/tmp/arkex-ic-thumbnail-test
```

It checks public file-thumbnail routing, protocol fallback after errors/empty replies, removed
handles and disconnected sessions. This does not replace actual-device preview acceptance.

## Android portable protocol acceptance

Connect one unlocked Android in PTP/photo-transfer mode. Run the read-only probe with
`ARKEX_PORTABLE_EXPECT_PROTOCOL=ptp cargo run --locked -p arke-platform --example mtp_latency --features test-support`.
It checks the reported protocol, repeated discovery and storage listing. In ArkeX, enter from the
sidebar and verify `ptp://` in the editable address, photo navigation, thumbnails and full preview.
Switch the phone to MTP/file transfer, then repeat with `ARKEX_PORTABLE_EXPECT_PROTOCOL=mtp` and
verify `mtp://`. Old locations from the other mode must not open the new device session. USB
compatible-ID reads do not claim an interface, enumerate photos or trigger camera-service takeover.
Unrecognized optional descriptors retain legacy MTP behavior; verify additional vendors separately.

## iPhone AFC acceptance

Connect exactly one already trusted USB iPhone, unlock it and keep its display on. The standalone
read-only acceptance uses the same portable facade as the app:

```sh
cargo run --locked -p arke-platform --example iphone_afc_acceptance --features test-support
```

It verifies the DCIM-only root, one photo folder, a bounded prefix, a decoded thumbnail and a
complete image read. Counts, sizes and timings are printed; device identifiers, file names,
pairing material and image contents are omitted. Mutation-policy checks use an unattached
synthetic identity, never an actual photo as a deletion target. No trust reset or device writes
are part of this acceptance.

In the development app, verify discovery with `afc://` locations, folder navigation, JPEG and HEIC/HEIF previews,
thumbnail-cache reuse, rapid selection changes and independent scrolling of preview details.
Unplug/replug should remove/restore the same device identity and reject stale operations.
Locked/untrusted phones must report access errors rather than empty successful listings. New
trust-prompt support and iCloud-library synchronization are outside this adapter's current scope.

## SMB and deferred-file acceptance

Use a disposable SMB share and temporary fixture files. Set `ARKEX_SMB_MOUNT_URL` and
`ARKEX_SMB_MOUNT_PASSWORD` in the environment, then run:

```sh
cargo run --locked -p arke-platform --example smb_mount_acceptance --features test-support
cargo run --locked -p arke-platform --example file_handoff_acceptance --features test-support
```

The SMB probe creates and removes only its unique child folder. It checks repeated mounting,
Unicode names, rename, 12 MiB integrity and empty files. `ARKEX_SMB_UNMOUNT=1` additionally
requests a verified non-forced unmount; enable it only for a disposable, independently owned
mount. Do not put real passwords in command arguments or logs. The file-handoff probe uses a
private pasteboard and does not replace the user's general clipboard. It verifies on-demand
materialization, caching, mixed local paths and clean failure through an actual child owner.

Qualify File Promise dragging with genuine NSDraggingSession producers and receivers, including
Finder, folders, partial failure and cancellation. A private pasteboard cannot substitute for
the native dragging context. Windows/MSVC, native Linux, Intel and macOS 13 remain separate
platform checks.
