#!/usr/bin/env python3
"""Regenerate crates/core/src/archive/libarchive/bindings.rs with bindgen 0.72.1 on macOS."""

import contextlib
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

DEFAULT_ARCHIVE = "libarchive-3.8.11.tar.xz"
FUNCTIONS = (
    r"archive_(version_number|read_(new|free|support_format_rar5?|open_filenames|next_header"
    r"|data|has_encrypted_entries)|error_string|filter_bytes|entry_(pathname(_utf8|_w)?"
    r"|filetype|size|is_encrypted|hardlink(_w)?))"
)
CONSTANTS = r"ARCHIVE_(EOF|OK|WARN|FATAL|VERSION_NUMBER)"


@contextlib.contextmanager
def resolve_release(arg: pathlib.Path):
    if arg.is_dir():
        yield arg
        return
    if not arg.is_file():
        raise SystemExit(f"libarchive release path not found: {arg}")
    with tempfile.TemporaryDirectory(prefix="libarchive-bindgen-") as tmp:
        with tarfile.open(arg, "r:*") as archive:
            members = [
                member
                for member in archive.getmembers()
                if member.name.endswith(("/libarchive/archive.h", "/libarchive/archive_entry.h"))
            ]
            if len(members) != 2:
                raise SystemExit(f"Expected archive.h and archive_entry.h in {arg}")
            archive.extractall(tmp, members=members, filter="data")
        root = pathlib.Path(tmp) / pathlib.Path(members[0].name).parts[0]
        yield root


def generate(release: pathlib.Path) -> str:
    source = release / "libarchive"
    sdk = subprocess.check_output(["xcrun", "--show-sdk-path"], text=True).strip()
    bindings = subprocess.check_output(
        [
            "bindgen",
            str(source / "archive_entry.h"),
            "--allowlist-function",
            FUNCTIONS,
            "--allowlist-var",
            CONSTANTS,
            "--no-doc-comments",
            "--no-layout-tests",
            "--disable-header-comment",
            "--",
            "-include",
            str(source / "archive.h"),
            "-isysroot",
            sdk,
            "-DLIBARCHIVE_STATIC",
        ],
        text=True,
    )

    # Use the aliases from the respective target headers instead of Darwin's typedefs.
    bindings, count = re.subn(
        r"pub type __uint16_t = [^\n]+\n.*?pub type wchar_t = [^\n]+\n",
        """#[cfg(windows)]
pub type mode_t = u16;
#[cfg(not(windows))]
pub type mode_t = libc::mode_t;
#[cfg(windows)]
pub type wchar_t = u16;
""",
        bindings,
        flags=re.S,
    )
    assert count == 1, f"expected Darwin typedef block once, matched {count}"

    for name in (
        "archive_version_number",
        "archive_read_open_filenames",
        "archive_entry_pathname_utf8",
        "archive_entry_pathname_w",
        "archive_entry_hardlink_w",
    ):
        cfg = (
            "test"
            if name == "archive_version_number"
            else ("windows" if name.endswith("_w") else "not(windows)")
        )
        declaration = f'unsafe extern "C" {{\n    pub fn {name}('
        assert declaration in bindings, f"missing declaration for {name}"
        bindings = bindings.replace(declaration, f"#[cfg({cfg})]\n{declaration}", 1)

    # archive.h declares this function only on Windows.
    needle = 'unsafe extern "C" {\n    pub fn archive_read_next_header'
    assert needle in bindings, "missing archive_read_next_header anchor"
    bindings = bindings.replace(
        needle,
        """#[cfg(windows)]
unsafe extern "C" {
    pub fn archive_read_open_filenames_w(
        archive: *mut archive,
        filenames: *mut *const wchar_t,
        block_size: usize,
    ) -> ::std::os::raw::c_int;
}
"""
        + needle,
        1,
    )

    bindings, const_count = re.subn(
        r"(ARCHIVE_(?:VERSION_NUMBER|OK|EOF)): u32",
        r"\1: i32",
        bindings,
    )
    assert const_count == 3, f"expected 3 unsigned archive constants, matched {const_count}"

    version_decl = "pub const ARCHIVE_VERSION_NUMBER: i32 ="
    assert version_decl in bindings, "missing ARCHIVE_VERSION_NUMBER constant"
    bindings = bindings.replace(version_decl, f"#[cfg(test)]\n{version_decl}", 1)
    bindings = re.sub(r"(?m)^(\s*)pub ", r"\1pub(super) ", bindings)

    version = release.name.removeprefix("libarchive-")
    return (
        f"// Generated from libarchive {version} with bindgen 0.72.1.\n"
        "// The platform types and Windows wide-path declarations follow archive_entry.h and archive.h.\n"
        '#![expect(non_camel_case_types, reason = "C API type names from bindgen")]\n\n'
        + bindings
    )


def format_rust(source: str, workspace: pathlib.Path) -> str:
    rustfmt = shutil.which("rustfmt")
    if rustfmt is None:
        raise SystemExit("rustfmt is required to emit reproducibly formatted bindings.rs")
    result = subprocess.run(
        [rustfmt, "--edition", "2024", "--config-path", str(workspace), "--emit", "stdout"],
        cwd=workspace,
        input=source,
        text=True,
        capture_output=True,
        check=True,
    )
    return result.stdout


def main() -> None:
    script_dir = pathlib.Path(__file__).resolve().parent
    workspace = script_dir.parents[1]
    destination = workspace / "crates/core/src/archive/libarchive/bindings.rs"

    args = sys.argv[1:]
    check = False
    if "--check" in args:
        check = True
        args.remove("--check")
    if len(args) > 1:
        raise SystemExit("Usage: generate-bindings.py [--check] [libarchive-dir-or-tarball]")
    target = pathlib.Path(args[0]).resolve() if args else (script_dir / DEFAULT_ARCHIVE)

    with resolve_release(target) as release:
        rendered = format_rust(generate(release), workspace)

    if check:
        existing = destination.read_text() if destination.exists() else ""
        if existing != rendered:
            raise SystemExit(f"{destination} is out of date with {target}")
        return

    destination.write_text(rendered)


if __name__ == "__main__":
    main()
