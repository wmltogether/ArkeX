# Contributing

Bug reports, ideas and feedback are very welcome as
[issues](https://github.com/wmltogether/ArkeX/issues). The notes below are for building ArkeX yourself
or working on a fork.

## Development

ArkeX is an independent fork of [Arke](https://github.com/Koimsurai/Arke) developing macOS support while maintaining the Windows implementation. Report changes through issues. The repository currently closes external pull requests automatically. The Rust crate names follow upstream.

### Verification

Run checks appropriate to the changed behavior from the Cargo workspace:

```sh
node tools/check-architecture.mjs
node --test tools/check-architecture.test.mjs
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace --profile ci
```

For native macOS changes, also build the bundle with `./script/build_and_run.sh --build-only`
and observe the affected native behavior. Windows requires MSVC; Linux app, services, desktop
integration and packaging need native Linux checks. `ARKE_UNPORTED=1` permits compile checks
for other unported targets. Record commands, observed outcomes and untested targets separately;
a compile check or historical test run does not establish current runtime acceptance.

### macOS

Install Xcode with the macOS SDK, CMake, Python 3 and the Rust toolchain named in `rust-toolchain.toml`. From the workspace root:

```sh
./script/build_and_run.sh             # build and open ArkeX.app
./script/build_and_run.sh "$PWD"      # browse this checkout
./script/build_and_run.sh --build-only
```

The script prepares the [Apple renderer patches](third_party/README.md#gpui-pre-apple-0314)
under `target/`. Before using Cargo directly on macOS, run `cargo xtask gpui-patches prepare-apple`
once per checkout, after `cargo clean` and when the GPUI patches change.

Use the same script for the Codex Run action and local GUI debugging. It builds first, then requests a normal quit of the development app at the exact bundle path and waits for it to exit before launching. If it is still quitting, the script stops and reports it. Concurrent runs sharing a Cargo target directory are serialized. Use `--build-only` for compile checks while keeping the current window open. When comparing appearance settings or launch arguments, rerun the script so each check replaces the previous instance.

The build targets macOS 13.0. `script/macos/Info.plist` sets the deployment version and declares the permissions described in [system changes](docs/system-changes.md#macos). The development script signs the complete bundle ad hoc by default. Set `ARKEX_MACOS_SIGN_IDENTITY` to an Apple-issued signing identity from your keychain when testing permissions across rebuilds. For distribution outside the Mac App Store, Developer ID signing and notarization enable normal Gatekeeper verification. Free ad hoc builds can also be distributed; users may need to allow the app in Privacy & Security on first launch.

To include the Finder **ArkeX → Add to Shelf** submenu, set `ARKEX_MACOS_FINDER_TEAM_ID` to the team ID matching `ARKEX_MACOS_SIGN_IDENTITY`. The build signs the host and the sandboxed Finder Sync extension with an App Group shared by that team. Enable the extension in macOS System Settings and choose monitored directories in ArkeX Settings. The initial scope is empty. Clearing the scope removes the submenu from those directories.

The development bundle lives under Cargo's target directory at `debug/ArkeX.app`. Its bundle identifier is `com.arkex.app`, and its executable is `Contents/MacOS/arkex`. Settings use `~/Library/Application Support/ArkeX`, and caches use `~/Library/Caches/ArkeX`. Portable installation is Windows-only. This development build has been exercised on Apple Silicon.

The optional current-user index service is enabled from Settings › Search. macOS 13 and later
use SMAppService to register the bundled `com.arkex.app.indexd` LaunchAgent. Building the bundle
does not register it. If approval is pending, use the Login Items settings entry and return to
ArkeX to refresh its status. Remove the service in ArkeX before deleting or moving a registered
development bundle. Registration does not grant file access or Full Disk Access.

For a disposable service fixture, use the standalone `arkex-indexd run` with `HOME` pointing to
an owned temporary directory. `arkex-indexd status` checks that user's IPC endpoint. The app's
`arkex --indexd run` and `arkex --indexd status` use the same backend without opening a window.
Stop a foreground fixture with SIGTERM or Ctrl+C. The service tracks metadata and live changes;
a restart or event gap invalidates old cursors and requires a new listing. It does not replay
durable FSEvents history across daemon restarts.

Desktop single-instance forwarding is separate from the index service. The macOS adapter
reports desktop `--quit` as unsupported and cannot provide desktop `--background` residency.

On macOS, GPUI needs both `font-kit` for text and `runtime_shaders` for runtime Metal shader compilation. The sidebar and toolbar use AppKit Liquid Glass on macOS 26 and later. Earlier systems use GPUI's blur. The Solid setting and the system's Reduce Transparency preference select an opaque frame. Inspect a real window for legible text, one set of native window controls and a sidebar that responds to the backdrop.

Context-menu material, theme tints and shadows follow the [design guide](docs/design.md).
Keep native material bounded to the panel and active in nonactivating windows, with normal
text/icon opacity and a clear native shadow margin.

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

### MTP acceptance on macOS

Unlock an Android device and select File Transfer. ArkeX opens a client session through the
public ImageCaptureCore PTP API. USB is the fallback; after an exclusive-access failure it
temporarily terminates only the current user's verified `ptpcamerad` and `mscamerad-xpc`
processes and immediately retries once. It changes no launchd configuration. This recovery
runs silently; a remaining failure follows ordinary device error handling. Never reset a
healthy device or replay a timed-out write: the write outcome may be unknown.

The primary transport uses bounded 8 MiB transactions (16 MiB maximum command payload).
Large uploads and empty files require Android's edit-object extensions; unsupported devices
return an error before upload. Images alone are eligible for automatic thumbnails or explicit
previews; copying other file types does not depend on preview support.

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

The example serves the framework's main-thread run loop, requires ImageCaptureCore rather
than accepting a USB fallback, round-trips each file byte for byte and deletes only its new
child tree. Remove the parent fixture separately after verifying ownership. Device-to-device
copies stage through local storage. Hotplug, multiple devices, files over 4 GiB, Intel and
the oldest supported macOS need separate physical acceptance.

### SMB and deferred-file acceptance on macOS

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

### Windows

Install CMake alongside the MSVC build tools.

```sh
cargo arkex
cargo nextest run --workspace
cargo lint
cargo fmt --all
```

Tests run with [cargo-nextest](https://nexte.st) (`cargo install cargo-nextest --locked`).
CI runs on pushes to `main` and on pull requests: fmt, [typos](https://github.com/crate-ci/typos)
(spelling), [cargo-shear](https://github.com/Boshen/cargo-shear) (unused dependencies), clippy,
tests and `cargo deny`. Run the same checks locally with `typos` and `cargo shear`
(`cargo install typos-cli cargo-shear --locked`).

Lints are set once in the workspace `Cargo.toml` (`clippy::pedantic` on, with a short list of
documented exceptions) and the rest of clippy's configuration in `clippy.toml` (std's locks are
disallowed in favor of `parking_lot`). `todo!`, `dbg!`, `println!`, `mod.rs` files and unsafe
blocks without a `// SAFETY:` comment or with more than one unsafe operation fail the build. A lint exception in code is `#[expect(..., reason = "...")]`,
not `#[allow]`, so one the code no longer needs is reported.

Use English for development documentation, comments, logs, test descriptions and commit messages. Translate user-facing text through the existing locale files.

Express business rules with domain names, types and explicit control flow. Before adding a comment, try naming the decision or simplifying the branch. Keep a comment when a reader needs information the code cannot convey, such as the reason for a platform workaround, an ordering invariant, a public API contract or the safety argument for an unsafe operation. Update the comment with the behavior it explains. Omit narration of assignments, loops and obvious steps.

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org):
`feat(search): add size filter`, `fix(dnd): keep selection after drop`. Keep the subject under
72 characters; use the body, if needed, for why. To check them locally, run
`git config core.hooksPath .githooks` once.

End each Git commit created by Codex with the exact trailer `Co-Authored-By:codex` in its own paragraph.

Ground rules for the code:

- Nothing slow on the UI thread: file system, shell and network calls run on background
  threads and report back.
- The registry is only written by the opt-in "Open folders in ArkeX" setting, only under
  `HKEY_CURRENT_USER\Software\Classes`, through `arke_core::folder_handler` (previous values
  backed up and restored exactly when the setting is turned off). The one exception is ArkeX's
  COM class for programs running as administrator, under `HKEY_LOCAL_MACHINE\Software\Classes`
  (`arke_core::folder_handler::machine`), written and removed only by a short elevated run of the
  exe the user approved (`--register-elevated`, `--unregister-elevated`). Tests use the in-memory
  registry, never the real one. The optional index service is installed only when the user asks,
  with administrator approval (the Service Control Manager then records it under
  `HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services`).
- Third-party shell extensions are never loaded into the ArkeX process; the Windows context
  menu is read in a separate `--shell-host` process.
- UI text lives in `crates/app/locales/*.yml` (split by topic: settings, menus, operations,
  browse, workspace, first_run, network), `crates/core/locales/core.yml` and
  `crates/remote/locales/remote.yml`, every key in every language ArkeX ships.
- Anything ArkeX leaves on the system outside its own folders (a shortcut, a Credential Manager
  entry, the jump list, the search service) must also be undone by "Remove ArkeX from this PC"
  (`crates/app/src/uninstall.rs`). Try `arkex --uninstall` only on a copy of the exe with
  `APPDATA` and `LOCALAPPDATA` pointing into `%TEMP%` and `ARKE_UNINSTALL_SANDBOX=1`, which leaves
  out the service, saved passwords and the jump list; `--dry-run` only lists the steps.
- "Report a problem" passes the log through `arke_core::scrub`, which hides the profile folder,
  account, computer and server names. Still never log passwords or file contents.
- Tests must not touch real user files; use `FakeFs` or a temp directory made with the `tempfile` crate (`tempfile::tempdir()`, deleted on drop, also when a test panics), not a name of your own under `%TEMP%`.
- Resolve user settings, state, and caches through `crates/platform/src/paths.rs`. Windows uses AppData, macOS uses the user's Library, and Linux uses the XDG configuration, state, and cache roots.
- Calls into the operating system go in `crates/platform` (arke-platform), one module per system
  (`windows`, `macos` and `linux`). It never depends on arke-app or GPUI: what it needs of the app (settings,
  translated words, the version) is passed in, and the text users see for its errors is the app's
  (`crates/app/src/shell.rs`). Only the glue that needs the app stays in
  `crates/app/src/platform/`.
- `render` only draws: no system calls, no file writes, and no copy of the state built only to
  compare it with the last frame's (compare a revision or the fields in place).
- Buttons, switches, checkboxes, links, cards, menu rows, dropdown lists and dialogs come from
  `arke_ui::components`, not a local copy in the module that needs one; a look they don't have
  yet is added there as a variant ([docs/architecture.md](docs/architecture.md#components)).
- Colors, sizes, type, motion, focus and copy follow the design rules in
  [docs/design.md](docs/design.md).
- How the crates depend on each other, the shared helpers to use instead of a new copy, and what
  the source checks enforce: [docs/architecture.md](docs/architecture.md).
- GPUI's code in `third_party/` changes only with a patch in `third_party/patches/`
  (`cargo xtask gpui-patches export`, then `check`; see
  [third_party/README.md](third_party/README.md)).
- Code, comments, log messages and tests are in English.

### Linux preview

Linux now uses the native platform adapter, with Wayland and X11 support. Install the system
libraries with `sh packaging/linux/build-deps.sh`, then run:

```sh
cargo run --locked -p arke-app --bin arkex
```

CMake and a C compiler are required for archive readers. GStreamer development
libraries are needed when building `arke-video-host`; the separate `arkex-video-host` program
keeps GStreamer out of the main executable. `ARKE_UNPORTED=1` is only for compiling an
unsupported target, not the native Linux preview.

See [Linux packaging](packaging/linux/README.md) for tarballs, packages, preview channels and
release smoke tests. The fork's executable, desktop identity and installation paths are separate
from upstream Arke. Signed package repository enrollment remains unavailable until the fork
configures its own repository and key.

## Port milestones and upstream integration

| Milestone | Acceptance |
| --- | --- |
| 1. Native build | Build the bundle with the pinned toolchain. Launch it with a fixture folder and record its first frame and the expected entry count. |
| 2. Browsing, paths and settings | Verify navigation, Unicode paths, preferences on restart, and both APFS case modes. Exercise secondary-click context menus, keyboard focus, and menu materials with and without Liquid Glass. |
| 3. File operations | Test copy, move, rename, Trash and undo on disposable fixtures. Exercise macOS privacy prompts, grant and revocation, ordinary permission errors, cancellation, and a failed cross-volume copy. |
| 4. Search | Compare results with a scoped directory traversal. Probe each volume before trying bulk enumeration or `searchfs`. Compare Spotlight coverage and FSEvents replay separately. Enable acceleration only after checking completeness and measuring cost. |
| 5. Distribution | Validate the supported CPU and macOS versions, accessibility, signing, notarization and update identity. Build and test the Windows installer separately. |

On Apple Silicon, the development bundle has rendered a window and listed a real directory. Automated tests cover typed navigation, tab switching and reloading a saved preference. Volume-specific behavior, macOS keyboard conventions and Windows/MSVC runtime regression are still open.

Keep fork identity, macOS adapters and shared behavior changes in reviewable commits. Preserve upstream crate names and keep target dependencies conditional. When integrating upstream, start from a clean checkpoint, record the incoming revision and review edits to shared paths, settings formats, launchers and release identities. Re-run the Windows/MSVC checks and the macOS build, native path tests and launch smoke on the merge result. Upstream release tags and binaries belong to Arke.

## Releases

Change `repo` in `release.toml` to point an ArkeX build at another GitHub repository. The
`github_web` and `github_api` settings control the app's web and API base URLs. On macOS,
Settings › About checks that repository and opens the version's release page in the default
browser, where users download the DMG themselves. If GitHub limits the REST API, ArkeX reads the public release feed and confirms the image
on the release's asset list. Attach macOS images to the GitHub Release as
`arkex-<version>-macos-arm64.dmg` for Apple Silicon,
`arkex-<version>-macos-x64.dmg` for Intel, or `arkex-<version>-macos-universal.dmg` for both.
Use the release tag's version without the leading `v`. Users install the downloaded bundle manually.

The **macOS release** workflow runs only when manually dispatched; ordinary pushes do not build DMGs. Use Actions > macOS release > Run workflow, select the branch and choose `nightly` (or `rc` with an unused RC number). Leave `publish` disabled to upload verified DMGs and SHA-256 checksums as one-day Actions artifacts, or enable it to publish a GitHub Release. Stable requires consuming changesets with the existing versioning tool first. Both architectures must pass source checks, the native suite and mounted-image verification before publication. Daily development uses the existing build/test workflow and `./script/build_and_run.sh`, without DMG packaging.

Apple Silicon uses macOS 26. Intel uses `macos-15-intel` while the macOS 26 Intel virtual machines have a known [IconServices hang](https://github.com/actions/runner-images/issues/14751). Both run the full native suite; compiler caches are separated by runner image. Re-evaluate the Intel image when that issue is resolved. The app's minimum version remains macOS 13.0.

The workflow uses GitHub's repository token and ad hoc signing; no Apple certificate, private key or notarization credential is required. It creates a draft Release, uploads the verified assets, then publishes it. A retry may replace files only in a matching workflow-owned draft at the same commit. Published Releases and Windows publishing/signing are unchanged. RC and nightly releases are prereleases and do not replace the latest stable release.

For a local candidate after generating license texts with `cargo xtask licenses`:

```sh
version=$(cargo xtask release-version rc --number 1)
./script/macos/package.sh "$version" rc
```

The package script builds without opening the GUI. It shares bundle assembly with the development script, includes the Dock icon and opt-in indexd LaunchAgent, and verifies the executable version, architecture, macOS 13.0 minimum, ad hoc signature and runtime dependencies from a read-only mounted DMG. Image creation and mounting prefer `diskutil image` when available and retain `hdiutil` on older build hosts. Images are ejected with `diskutil eject`. Bundle version fields contain the numeric base version; the executable and filename retain the full RC/nightly version. Finder Services remain available. The optional Finder Sync extension requires an Apple-issued signing identity and is excluded from these ad hoc packages.

Windows uses the same repository for its signed EXE and installer updates. Windows development
builds check on request, while release-channel builds can also update automatically.

The Windows release workflow builds the executable and installer for three channels:

| Channel | Version | When |
| --- | --- | --- |
| Nightly | `0.2.0-nightly.20261110` | by hand (Actions › nightly › Run workflow) |
| RC | `0.2.0-rc.1` | before a stable release |
| Stable | `0.2.0` | after the RC |

The nightly workflow's daily schedule is off for now, so the releases page isn't flooded with
prereleases; it still has a dry-run option that builds both exes without publishing.

Record user-visible changes as changesets:

```bash
cargo xtask change minor "Tabs can be reordered by dragging" --zh-TW "分頁可以拖曳排序" --zh-CN "标签页可以拖动排序"
cargo xtask status
```

`patch` is a fix, `minor` a feature, `major` a breaking change. The files in `.changeset/` use
the same format as changesets and knope, with the two translations added (see
`.changeset/README.md`): ArkeX shows each version's notes in the user's language, from the three
changelogs built into the exe.

Stable release:

```bash
cargo xtask version            # consume changesets, bump Cargo.toml, update CHANGELOG.md
cargo xtask licenses           # refresh THIRD_PARTY_LICENSES.md (git add it if it is new)
git commit -am "chore(release): 0.2.0"
git tag v0.2.0
git push --follow-tags         # the release workflow tests, builds and publishes
```

The release workflow fails if the tag isn't the version xtask would publish (the `Cargo.toml`
version for stable, the next version plus `-rc.N` for an RC). Tests and the build run with a
read-only token; only the final job, which uploads what was built, can write to the repo.

`cargo xtask build <nightly|rc|stable>` packages locally into `dist/` (`arkex-<version>.exe` for
x64 and `arkex-<version>-arm64.exe`, each with a `.sha256` used by the updater, release notes and
`THIRD_PARTY_LICENSES.md`). It first regenerates `THIRD_PARTY_LICENSES.md`, the full license texts
of everything in the exe, with [cargo-about](https://github.com/EmbarkStudios/cargo-about)
(`cargo install cargo-about --locked --features cli`; `about.toml` mirrors the `deny.toml`
allowlist); the exe embeds it for Settings › About › Licenses. `cargo xtask licenses` does only
that step; commit the file when dependencies change.
ARM64 needs the MSVC ARM64 build tools; `--arch x64` builds only x64. `cargo xtask publish <channel>` uploads to the repo in
`release.toml` and needs `GITHUB_TOKEN`; with `--prebuilt` it uploads what is already in `dist/`
instead of building. Each published file has a `.sha256` and a minisign `.minisig` (signed with
`MINISIGN_SECRET_KEY`; the public key is in `crates/app/src/update_sig.rs`), and a stable release's
copies under names without the version (`arkex.exe`, `arkex-arm64.exe`, `arkex-setup.exe`,
`arkex-arm64-setup.exe`, the README's download links) have their own `.sha256` and `.minisig`, so a
download through those links can be verified too (`minisign -Vm arkex.exe -P <public key>`).
