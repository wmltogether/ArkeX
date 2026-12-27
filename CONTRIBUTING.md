# Contributing

Report bugs, ideas and proposed changes through [issues](https://github.com/wmltogether/ArkeX/issues).
ArkeX currently closes external pull requests automatically. This guide covers local development
and work on forks; ArkeX maintains macOS support alongside the upstream Windows implementation.

## Development

Use the Rust toolchain pinned in `rust-toolchain.toml`. Install
[cargo-nextest](https://nexte.st) for tests (`cargo install cargo-nextest --locked`).

### macOS

Install Xcode with the macOS SDK, CMake and Python 3. From the Cargo workspace:

```sh
./script/build_and_run.sh             # build and open ArkeX.app
./script/build_and_run.sh "$PWD"      # browse this checkout
./script/build_and_run.sh --build-only
```

Use this script for local GUI development and the Codex Run action. It prepares the Apple
renderer patches and normally quits the previous development instance before relaunching.
Use `--build-only` to keep the current instance open. The bundle is `target/debug/ArkeX.app`
(or under the configured Cargo target directory), ad hoc signed, and targets macOS 13.0.

Before invoking Cargo directly, prepare the renderer patches once per checkout, after
`cargo clean`, and when those patches change:

```sh
cargo xtask gpui-patches prepare-apple
```

See [macOS development and acceptance](docs/macos-development.md) for optional signing,
Finder integration, icon maintenance and physical-device tests. Permissions and persistent
system changes are documented in [system changes](docs/system-changes.md#macos).

### Windows

Install CMake and the MSVC build tools:

```sh
cargo arkex
```

### Linux preview

Install system libraries, CMake and a C compiler, then run:

```sh
sh packaging/linux/build-deps.sh
cargo run --locked -p arke-app --bin arkex
```

GStreamer development libraries are additionally needed for `arke-video-host`.
See [Linux packaging](packaging/linux/README.md) for packages and release smoke tests.
`ARKE_UNPORTED=1` permits compile checks for other unsupported targets.

### Verification

Run checks appropriate to the changed behavior from the Cargo workspace:

```sh
node tools/check-architecture.mjs
node --test tools/check-architecture.test.mjs
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo nextest run --locked --workspace --profile ci
```

CI also runs spelling, unused-dependency and dependency-policy checks. Install local tools with
`cargo install typos-cli cargo-shear --locked`; run `typos`, `cargo shear` and `cargo deny check`
as appropriate. Workspace lint policy lives in `Cargo.toml` and `clippy.toml`.

For native macOS changes, also build with `./script/build_and_run.sh --build-only` and observe
the affected behavior in the app. Windows needs MSVC runtime checks; Linux desktop integration
and packaging need native Linux checks. Record actual results and outstanding platform checks;
compile-only checks do not establish native runtime acceptance.

## Code and changes

Write development documentation, comments, logs, tests and commit messages in English.
Add user-facing translations to the existing locale files, with every supported language covered.
Comments should explain non-obvious contracts or workarounds rather than repeat the code.

Keep slow filesystem, shell and network work off the UI thread. Use owned temporary fixtures
or fakes for tests, and never log passwords or file contents. System integration must be opt-in
and reversible; consult [system changes](docs/system-changes.md) before changing persistent state.

Follow the [architecture](docs/architecture.md) for module boundaries and shared components,
and the [design guide](docs/design.md) for UI work. Keep native behavior behind platform facades;
shared code consumes semantic properties. Review changes to shared paths, settings and release
identities for their impact on other platforms.

Use the [vendor patch workflow](third_party/README.md) for GPUI changes and record user-visible
changes in the [changeset format](.changeset/README.md):

```sh
cargo xtask change patch "Describe the user-visible fix" --area files --issues 312 --zh-TW "修正說明" --zh-CN "修复说明"
cargo xtask status
```

`patch` is a fix, `minor` a feature, `major` a breaking change; `--area` selects the notes
section, and `--behavior` marks behavior changes.

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org), with a
subject under 72 characters. Enable the local hook with `git config core.hooksPath .githooks`.

## Port milestones and upstream integration

Qualify changed native behavior on the supported systems with disposable fixtures; use
[macOS acceptance](docs/macos-development.md) and [Linux packaging](packaging/linux/README.md)
for specialized checks. Current capabilities and restrictions belong in the
[architecture](docs/architecture.md) and [system changes](docs/system-changes.md), rather than
historical milestone results in this guide.

Preserve upstream crate names and conditional target dependencies. Integrate from a clean
checkpoint, record the incoming revision, and verify the merge on macOS and Windows/MSVC.
Upstream release tags and binaries belong to Arke.

## Releases

See [Releases](docs/releases.md) for platform-specific packaging, versioning and publication.
