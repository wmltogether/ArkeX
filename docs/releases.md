# Releases

Release configuration lives in `release.toml`: `repo` selects the GitHub repository,
and `github_web` / `github_api` select its web and API endpoints. User-visible release notes
come from the [changeset workflow](../.changeset/README.md).

## macOS

The **macOS release** workflow runs only when manually dispatched; ordinary pushes do not build DMGs. Use Actions > macOS release > Run workflow, select the branch and choose `nightly` (or `rc` with an unused RC number). Leave `publish` disabled to upload verified DMGs and SHA-256 checksums as one-day Actions artifacts, or enable it to publish a GitHub Release. Stable requires consuming changesets with the existing versioning tool first. Both architectures must pass source checks, the native suite and mounted-image verification before publication. Daily development uses the existing build/test workflow and `./script/build_and_run.sh`, without DMG packaging.

The workflow uses the repository token and ad hoc signing. RC and nightly releases are
prereleases and do not replace the latest stable release. Retries may replace assets only
in the matching workflow-owned draft; they cannot overwrite a published release.

Attach manually built images as `arkex-<version>-macos-arm64.dmg` or
`arkex-<version>-macos-x64.dmg`, with their `.sha256` files and `THIRD_PARTY_LICENSES.md`.
Use the release tag's version without the leading `v`. macOS updates open the release page
for manual download and installation.

The macOS workflow uses the current app version, with a nightly date or RC number appended.
Update the app version explicitly when a new base version is intended.

For a local candidate after generating license texts with `cargo xtask licenses`:

```sh
app_version=$(cargo metadata --locked --no-deps --format-version 1 |
  python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "arke-app"))')
version="$app_version-rc.1"
./script/macos/package.sh "$version" rc
```

The local DMG is ad hoc signed and is not notarized. The script verifies its mounted bundle,
version, architecture, minimum OS, signature and runtime dependencies before writing `dist/`.
It also verifies the bundled `Contents/Resources/Extensions/libarkex_plugin_archiver.dylib`
architecture, minimum OS, install name, system-only dependencies and signature. The optional
Finder Sync extension is excluded from ad hoc packages.

## Windows

Windows uses the same repository for its signed EXE and installer updates. Windows development
builds check on request, while release-channel builds can also update automatically.

The Windows release workflow builds the executable and installer for three channels:

| Channel | Version | When |
| --- | --- | --- |
| Nightly | `<next>-nightly.YYYYMMDD` | by hand (Actions › nightly › Run workflow) |
| RC | `<next>-rc.N` | before a stable release |
| Stable | `<current>` | after the RC |

The nightly workflow's daily schedule is off for now, so the releases page isn't flooded with
prereleases; it still has a dry-run option that builds both exes without publishing.

Stable release:

```bash
cargo xtask version            # consume changesets, bump Cargo.toml, update CHANGELOG.md
cargo xtask licenses           # refresh THIRD_PARTY_LICENSES.md (git add it if it is new)
version=$(cargo xtask release-version stable)
git commit -am "chore(release): $version"
git tag "v$version"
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
