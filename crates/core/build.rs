// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Rebuilds translations and links the pinned libarchive reader.

#![expect(
    clippy::panic,
    reason = "A failing build script should panic; cargo shows the message and stops"
)]

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

const LIBARCHIVE_SOURCE: &str = "libarchive-3.8.11";

fn main() {
    println!("cargo:rerun-if-changed=locales");
    let target = env_var("CARGO_CFG_TARGET_OS");
    if matches!(target.as_str(), "windows" | "macos" | "linux") {
        build_archive(&target);
    }
}

fn env_var(name: &str) -> String {
    env::var(name).unwrap_or_else(|error| panic!("Missing Cargo build variable {name}: {error}"))
}

fn env_os(name: &str) -> OsString {
    env::var_os(name).unwrap_or_else(|| panic!("Missing Cargo build variable {name}"))
}

fn unpack_source(cmake: &Path, archive: &Path, source: &Path, out: &Path) {
    let stamp = out.join(format!("{LIBARCHIVE_SOURCE}.unpacked"));
    let modified = |path: &Path| std::fs::metadata(path)?.modified();
    if source.join("CMakeLists.txt").is_file()
        && matches!((modified(archive), modified(&stamp)), (Ok(archive), Ok(stamp)) if archive <= stamp)
    {
        return;
    }
    if stamp.is_file() {
        std::fs::remove_file(&stamp).unwrap_or_else(|error| {
            panic!(
                "Cannot invalidate libarchive build stamp {}: {error}",
                stamp.display()
            )
        });
    }
    if source.is_dir() {
        std::fs::remove_dir_all(source).unwrap_or_else(|error| {
            panic!(
                "Cannot clear libarchive build source {}: {error}",
                source.display()
            )
        });
    }
    run(Command::new(cmake)
        .current_dir(out)
        .args(["-E", "tar", "xf"])
        .arg(archive));
    std::fs::write(&stamp, []).unwrap_or_else(|error| {
        panic!(
            "Cannot write libarchive build stamp {}: {error}",
            stamp.display()
        )
    });
}

fn build_archive(target: &str) {
    let manifest = PathBuf::from(env_os("CARGO_MANIFEST_DIR"));
    let archive = manifest
        .join("../../third_party/libarchive")
        .join(format!("{LIBARCHIVE_SOURCE}.tar.xz"));
    let out = PathBuf::from(env_os("OUT_DIR"));
    let source = out.join(LIBARCHIVE_SOURCE);
    let build = out.join(format!("{LIBARCHIVE_SOURCE}-build"));
    let lib = out.join(format!("{LIBARCHIVE_SOURCE}-lib"));
    let cmake = env::var_os("CMAKE").unwrap_or_else(|| "cmake".into());
    println!("cargo:rerun-if-changed={}", archive.display());
    for variable in [
        "CMAKE",
        "CMAKE_GENERATOR",
        "CMAKE_TOOLCHAIN_FILE",
        "MACOSX_DEPLOYMENT_TARGET",
        "CC",
    ] {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    unpack_source(Path::new(&cmake), &archive, &source, &out);
    let mut configure = Command::new(&cmake);
    configure.arg("-S").arg(&source).arg("-B").arg(&build);
    configure.args([
        "-DCMAKE_BUILD_TYPE=Release",
        "-DBUILD_SHARED_LIBS=OFF",
        "-DPOSIX_REGEX_LIB=LIBC",
    ]);
    configure.arg(format!(
        "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY={}",
        lib.display()
    ));
    configure.arg(format!(
        "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE={}",
        lib.display()
    ));
    for option in [
        "TEST",
        "INSTALL",
        "TAR",
        "CPIO",
        "CAT",
        "UNZIP",
        "XATTR",
        "ACL",
        "OPENSSL",
        "MD",
        "LIBB2",
        "CNG",
        "LIBXML2",
        "BSDXML",
        "EXPAT",
        "WIN32_XMLLITE",
        "PCREPOSIX",
        "PCRE2POSIX",
        "LIBGCC",
        "LZ4",
        "LZO",
        "LZMA",
        "ZSTD",
        "ZLIB",
        "BZip2",
    ] {
        configure.arg(format!("-DENABLE_{option}=OFF"));
    }

    assert_supported_toolchain(target);
    configure_platform(&mut configure, target);
    run(&mut configure);
    run(Command::new(cmake).arg("--build").arg(&build).args([
        "--config",
        "Release",
        "--target",
        "archive_static",
        "--parallel",
        &env::var("NUM_JOBS").unwrap_or_else(|_| "1".into()),
    ]));
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=archive");
    if target == "macos" {
        println!("cargo:rustc-link-lib=iconv");
    }
}

fn configure_platform(configure: &mut Command, target: &str) {
    let arch = env_var("CARGO_CFG_TARGET_ARCH");
    if target == "macos" {
        let cmake_arch = if arch == "aarch64" { "arm64" } else { &arch };
        let minimum = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "13.0".into());
        configure.arg(format!("-DCMAKE_OSX_ARCHITECTURES={cmake_arch}"));
        configure.arg(format!("-DCMAKE_OSX_DEPLOYMENT_TARGET={minimum}"));
    } else if target == "windows" {
        configure.arg("-DENABLE_ICONV=OFF");
        let default_generator = env::var_os("CMAKE_GENERATOR").is_none();
        if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            let host = env_var("HOST");
            if default_generator && host.contains("-windows-") {
                configure.args(["-A", if arch == "aarch64" { "ARM64" } else { "x64" }]);
            }
            let target_features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
            if target_features
                .split(',')
                .any(|feature| feature == "crt-static")
            {
                configure.args([
                    "-DCMAKE_POLICY_DEFAULT_CMP0091=NEW",
                    "-DMSVC_USE_STATIC_CRT=ON",
                ]);
            }
        }
    }
}

fn assert_supported_toolchain(target: &str) {
    let host = env_var("HOST");
    let native = match target {
        "macos" => host.ends_with("apple-darwin"),
        "linux" => host.contains("-linux-"),
        "windows" => host.contains("-windows-"),
        _ => false,
    };
    assert!(
        native || env::var_os("CMAKE_TOOLCHAIN_FILE").is_some(),
        "Building libarchive for {target} from {host} requires CMAKE_TOOLCHAIN_FILE"
    );
}

fn run(command: &mut Command) {
    let status = command.status().unwrap_or_else(|error| {
        panic!(
            "Cannot start {}: {error}. Install CMake to build libarchive.",
            Path::new(command.get_program()).display()
        )
    });
    assert!(
        status.success(),
        "libarchive build command failed: {command:?} ({status})"
    );
}
