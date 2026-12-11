# Bundled libarchive

ArkeX builds [libarchive 3.8.11](https://github.com/libarchive/libarchive/releases/tag/v3.8.11)
from the unmodified upstream release archive (`libarchive-3.8.11.tar.xz`).

- Upstream archive: `https://github.com/libarchive/libarchive/releases/download/v3.8.11/libarchive-3.8.11.tar.xz`
- Verified SHA-256: `a3dc0872b1b39da34dc18ef1b944f0f11ffd37425d70ae04be679279f1cf43d2`
- License notice: [COPYING](COPYING) (extracted verbatim from `libarchive-3.8.11/COPYING`, summarized
  in [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md), and embedded into Settings › About ›
  Licenses via `crates/app/src/build_info.rs`)

## Build scope

`crates/core/build.rs` unpacks `libarchive-3.8.11.tar.xz` into Cargo's `OUT_DIR` and builds the
`archive_static` CMake target offline without downloading dependencies. External compression
libraries, CLI tools and tests are disabled. ArkeX enables only `archive_read_support_format_rar`
and `archive_read_support_format_rar5`; ZIP, 7z, TAR, `.tar.gz`, `.tar.xz`, `.tar.bz2`, `.tar.zst`
and standalone `.gz` are decoded in Rust.

## Updating and regenerating bindings

The checked-in narrow FFI declarations live in `crates/core/src/archive/libarchive/bindings.rs`.
Normal builds compile directly against those checked-in declarations and do not run `bindgen`.

To regenerate `bindings.rs` reproducibly (for example after updating the pinned release):

1. Download the upstream `libarchive-<version>.tar.xz`, verify its SHA-256, replace the archive in
   `third_party/libarchive/`, and update `COPYING`, `README.md`, `THIRD_PARTY_NOTICES.md` and
   `LIBARCHIVE_SOURCE` in `crates/core/build.rs`.
2. On macOS with Xcode SDK (`xcrun`), `bindgen` 0.72.1, `libclang`, and `rustfmt` installed, run:

```sh
python3 third_party/libarchive/generate-bindings.py third_party/libarchive/libarchive-3.8.11.tar.xz
```

   You may also pass an already extracted `libarchive-<version>` directory, or omit the argument to
   default to `third_party/libarchive/libarchive-3.8.11.tar.xz`. The script formats the output with
   `rustfmt --edition 2024` so it matches `cargo fmt --all --check`.
3. Verify the exact runtime and header version check in `crates/core/src/archive/tests/system_readers.rs`
   (`libarchive::version()`).

The header-inclusion approach in `generate-bindings.py` was informed by
[AllenDang/libarchive-rs](https://github.com/AllenDang/libarchive-rs/tree/00d063ff64a3084c2aa4cfbc0788810f19c27c52)
as a reference only; ArkeX neither depends on nor embeds code from it.
