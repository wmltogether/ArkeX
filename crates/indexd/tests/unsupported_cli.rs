// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Standalone service rejection on targets without a native backend.

#![cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
#![expect(clippy::unwrap_used, reason = "a failing test should stop right there")]

use std::process::Command;

#[test]
fn unsupported_service_commands_fail_with_an_explicit_platform_error() {
    for command in ["run", "install", "uninstall"] {
        let output = Command::new(env!("CARGO_BIN_EXE_arkex-indexd"))
            .arg(command)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "{command} must not start a service"
        );
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("Unsupported"), "{command}: {error}");
        assert!(
            error.contains("Windows") && error.contains("Linux"),
            "{error}"
        );
    }
}
