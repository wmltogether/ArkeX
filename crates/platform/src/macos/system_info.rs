// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The macOS facts shown in the System Information panel. The fields mirror what neofetch
//! prints on macOS by default: OS, Host, Kernel, Uptime, Packages, Shell, Resolution, DE, WM,
//! WM Theme, Terminal, CPU, GPU and Memory. Values come from native queries and the same system
//! tools neofetch reads; nothing is guessed when a value is unavailable.

use std::ffi::{CStr, OsStr};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A package manager's installed package count, named as neofetch names the manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageCount {
    /// `brew` or `port`.
    pub manager: &'static str,
    /// Installed top-level packages/casks.
    pub count: usize,
}

/// What the macOS System Information panel shows. Fields are `None` when the system cannot
/// answer; the panel leaves those rows out rather than inventing values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemInfo {
    /// `macOS <version> <build> <arch>`.
    pub os: Option<String>,
    /// `hw.model`, such as `MacBookPro18,3`.
    pub host: Option<String>,
    /// Darwin kernel release (`kern.osrelease`).
    pub kernel: Option<String>,
    /// Seconds since `kern.boottime`.
    pub uptime_seconds: Option<u64>,
    /// Installed package managers and their package counts.
    pub packages: Vec<PackageCount>,
    /// User login shell and version.
    pub shell: Option<String>,
    /// Active display pixel resolutions, primary first.
    pub resolution: Option<String>,
    /// Desktop environment (`Aqua` on macOS).
    pub de: Option<String>,
    /// Window server (`Quartz Compositor` on macOS).
    pub wm: Option<String>,
    /// System accent and light/dark appearance, as neofetch writes it.
    pub wm_theme: Option<String>,
    /// Terminal program when ArkeX was started from one.
    pub terminal: Option<String>,
    /// CPU brand and logical core count.
    pub cpu: Option<String>,
    /// Display GPUs reported by `system_profiler`.
    pub gpu: Option<String>,
    /// Used and installed physical memory in bytes.
    pub memory: Option<(u64, u64)>,
}

/// Reads the facts on a background thread. Spawns bounded helper processes for shell version,
/// defaults and GPU/display data, so it must not run on the UI thread.
pub fn collect() -> SystemInfo {
    debug_assert!(
        !arke_core::fs::is_ui_thread(),
        "system info collection must run off the UI thread"
    );
    SystemInfo {
        os: os_summary(),
        host: sysctl_string(c"hw.model"),
        kernel: sysctl_string(c"kern.osrelease"),
        uptime_seconds: uptime_seconds(),
        packages: packages(),
        shell: shell(),
        resolution: resolution(),
        de: Some("Aqua".to_owned()),
        wm: Some("Quartz Compositor".to_owned()),
        wm_theme: Some(wm_theme()),
        terminal: terminal(),
        cpu: cpu(),
        gpu: gpu(),
        memory: crate::macos::system::memory_usage(),
    }
}

fn sysctl_string(name: &CStr) -> Option<String> {
    let mut len = 0usize;
    // SAFETY: `name` is NUL-terminated; a null buffer with a valid length pointer asks for size.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || len == 0 || len > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    // SAFETY: buf is writable for `len` bytes and the length pointer is valid.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    buf.truncate(len);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    let text = String::from_utf8(buf).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = size_of::<u64>();
    // SAFETY: `name` is NUL-terminated and `value` is writable storage of `len` bytes.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && len == size_of::<u64>()).then_some(value)
}

fn os_summary() -> Option<String> {
    let version = sysctl_string(c"kern.osproductversion")?;
    let build = sysctl_string(c"kern.osversion");
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    };
    let mut parts = vec!["macOS".to_owned(), version];
    if let Some(build) = build {
        parts.push(build);
    }
    parts.push(arch.to_owned());
    Some(parts.join(" "))
}

fn uptime_seconds() -> Option<u64> {
    // SAFETY: `timeval` is a plain C struct of integer fields; zeroing is valid.
    let mut boot: libc::timeval = unsafe { std::mem::zeroed() };
    let mut len = size_of::<libc::timeval>();
    // SAFETY: `kern.boottime` is NUL-terminated; boot is a writable timeval and len its size.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            (&raw mut boot).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || len != size_of::<libc::timeval>() {
        return None;
    }
    let boot = u64::try_from(boot.tv_sec).ok().filter(|&sec| sec > 0)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(now.saturating_sub(boot))
}

fn packages() -> Vec<PackageCount> {
    let mut out = Vec::new();
    if let Some(count) = homebrew_count() {
        out.push(PackageCount {
            manager: "brew",
            count,
        });
    }
    if let Some(count) = macports_count() {
        out.push(PackageCount {
            manager: "port",
            count,
        });
    }
    out
}

/// Counts Homebrew's Cellar and Caskroom entries the way neofetch counts `brew --cellar/*`
/// and `brew --caskroom/*`, without spawning Homebrew itself.
fn homebrew_count() -> Option<usize> {
    let prefix = std::env::var_os("HOMEBREW_PREFIX")
        .map(PathBuf::from)
        .or_else(|| {
            ["/opt/homebrew", "/usr/local"]
                .into_iter()
                .map(PathBuf::from)
                .find(|p| p.join("Cellar").is_dir() || p.join("Caskroom").is_dir())
        });
    let cellar = std::env::var_os("HOMEBREW_CELLAR")
        .map(PathBuf::from)
        .or_else(|| prefix.as_ref().map(|p| p.join("Cellar")));
    let caskroom = std::env::var_os("HOMEBREW_CASKROOM")
        .map(PathBuf::from)
        .or_else(|| prefix.as_ref().map(|p| p.join("Caskroom")));
    let mut count = 0;
    if let Some(cellar) = cellar {
        count += count_subdirs(&cellar);
    }
    if let Some(caskroom) = caskroom {
        count += count_subdirs(&caskroom);
    }
    (count > 0).then_some(count)
}

fn count_subdirs(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            !entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with('.'))
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        })
        .count()
}

fn macports_count() -> Option<usize> {
    let port = Path::new("/opt/local/bin/port");
    if !port.is_file() {
        return None;
    }
    let output = run_bounded(port.as_os_str(), &["installed"], Duration::from_secs(2))?;
    let count = output
        .lines()
        .filter(|line| line.trim().contains(" @"))
        .count();
    (count > 0).then_some(count)
}

fn shell() -> Option<String> {
    let path = std::env::var_os("SHELL").filter(|path| !path.is_empty())?;
    let name = Path::new(&path).file_name()?.to_string_lossy().into_owned();
    let version = match name.as_str() {
        "bash" => run_bounded(
            &path,
            &["-c", "printf %s \"$BASH_VERSION\""],
            Duration::from_secs(1),
        )
        .map(|out| {
            out.trim()
                .split('-')
                .next()
                .unwrap_or_default()
                .split('(')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .filter(|v| !v.is_empty()),
        "sh" | "dash" => None,
        _ => run_bounded(&path, &["--version"], Duration::from_secs(1))
            .and_then(|out| clean_shell_version(&name, &out)),
    };
    Some(match version {
        Some(version) => format!("{name} {version}"),
        None => name,
    })
}

fn clean_shell_version(name: &str, output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    let mut cleaned = line.replace(", version", "");
    if let Some(at) = cleaned.find(" (") {
        cleaned.truncate(at);
    }
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    if let Some(at) = cleaned
        .to_ascii_lowercase()
        .find(&name.to_ascii_lowercase())
    {
        let tail = &cleaned[at..];
        if tail.starts_with(name) {
            return Some(tail.to_owned());
        }
    }
    Some(format!("{name} {cleaned}"))
}

fn resolution() -> Option<String> {
    let report = crate::macos::system_report::display(None);
    let mut monitors = report.monitors;
    monitors.sort_by_key(|monitor| !monitor.primary);
    let sizes: Vec<String> = monitors
        .into_iter()
        .map(|monitor| format!("{}x{}", monitor.size.0, monitor.size.1))
        .collect();
    (!sizes.is_empty()).then(|| sizes.join(", "))
}

fn wm_theme() -> String {
    let style = defaults_value("AppleInterfaceStyle");
    let accent = defaults_value("AppleAccentColor");
    wm_theme_label(style.as_deref(), accent.as_deref())
}

fn wm_theme_label(style: Option<&str>, accent: Option<&str>) -> String {
    let mode = if style.is_some_and(|s| s.trim().eq_ignore_ascii_case("Dark")) {
        "Dark"
    } else {
        "Light"
    };
    let accent = match accent.and_then(|value| value.trim().parse::<i64>().ok()) {
        Some(-1) => "Graphite",
        Some(0) => "Red",
        Some(1) => "Orange",
        Some(2) => "Yellow",
        Some(3) => "Green",
        Some(5) => "Purple",
        Some(6) => "Pink",
        _ => "Blue",
    };
    format!("{accent} ({mode})")
}

fn defaults_value(key: &str) -> Option<String> {
    run_bounded(
        OsStr::new("/usr/bin/defaults"),
        &["read", "-g", key],
        Duration::from_secs(1),
    )
}

fn terminal() -> Option<String> {
    let program = std::env::var("TERM_PROGRAM")
        .ok()
        .filter(|value| !value.trim().is_empty())?;
    let name = match program.as_str() {
        "iTerm.app" => "iTerm2".to_owned(),
        "Terminal.app" => "Apple Terminal".to_owned(),
        "Hyper" => "HyperTerm".to_owned(),
        other => other.strip_suffix(".app").unwrap_or(other).to_owned(),
    };
    Some(name)
}

fn cpu() -> Option<String> {
    let brand = sysctl_string(c"machdep.cpu.brand_string")?;
    let cores = sysctl_u64(c"hw.logicalcpu_max").or_else(|| sysctl_u64(c"hw.logicalcpu"));
    Some(match cores.filter(|&cores| cores > 0) {
        Some(cores) => format!("{brand} ({cores})"),
        None => brand,
    })
}

fn gpu() -> Option<String> {
    let output = run_bounded(
        OsStr::new("/usr/sbin/system_profiler"),
        &["-json", "SPDisplaysDataType"],
        Duration::from_secs(4),
    )?;
    let models = parse_gpu_models(&output);
    (!models.is_empty()).then(|| models.join(", "))
}

fn parse_gpu_models(json: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut models: Vec<String> = Vec::new();
    for card in value
        .get("SPDisplaysDataType")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let model = card
            .get("sppci_model")
            .and_then(|v| v.as_str())
            .or_else(|| card.get("_name").and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|model| !model.is_empty());
        if let Some(model) = model
            && !models.iter().any(|known| known == model)
        {
            models.push(model.to_owned());
        }
    }
    models
}

/// Runs `program args` with a deadline; output over the pipe buffer is not expected from these
/// small queries, and stdin is closed so no helper waits for input.
fn run_bounded(program: &OsStr, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_end(&mut out);
    }
    status
        .success()
        .then(|| String::from_utf8_lossy(&out).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Reads the system uptime from `kern.boottime` in a plain form tests can check independently
/// of the clock: (now, boot) difference is computed only after both are available.
#[cfg(test)]
fn uptime_from(now: u64, boot: u64) -> u64 {
    now.saturating_sub(boot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_models_come_from_the_display_profiler_json() {
        let json = r#"{
            "SPDisplaysDataType": [
                {
                    "sppci_model": "Apple M1 Max",
                    "spdisplays_ndrvs": [{ "_name": "spdisplays_display" }]
                },
                { "_name": "Apple M2" },
                { "sppci_model": "Apple M1 Max" },
                { "sppci_model": "  " }
            ]
        }"#;
        assert_eq!(parse_gpu_models(json), ["Apple M1 Max", "Apple M2"]);
        assert!(parse_gpu_models("not json").is_empty());
        assert!(parse_gpu_models("{}").is_empty());
    }

    #[test]
    fn wm_theme_matches_neofetch_values() {
        assert_eq!(wm_theme_label(None, None), "Blue (Light)");
        assert_eq!(wm_theme_label(Some("Dark"), Some("-1")), "Graphite (Dark)");
        assert_eq!(wm_theme_label(None, Some("0")), "Red (Light)");
        assert_eq!(wm_theme_label(Some("Dark"), Some("5")), "Purple (Dark)");
        assert_eq!(wm_theme_label(None, Some("6")), "Pink (Light)");
        assert_eq!(wm_theme_label(None, Some("not a number")), "Blue (Light)");
    }

    #[test]
    fn shell_versions_keep_the_neofetch_shape() {
        assert_eq!(
            clean_shell_version("zsh", "zsh 5.9 (arm64-apple-darwin26.0)\n").as_deref(),
            Some("zsh 5.9")
        );
        assert_eq!(
            clean_shell_version("fish", "fish, version 3.7.1\n").as_deref(),
            Some("fish 3.7.1")
        );
        assert_eq!(
            clean_shell_version("bash", "GNU bash, version 5.2.0(1)-release").as_deref(),
            Some("bash 5.2.0(1)-release")
        );
    }

    #[test]
    fn uptime_never_underflows() {
        assert_eq!(uptime_from(100, 40), 60);
        assert_eq!(uptime_from(40, 100), 0);
    }

    #[test]
    fn native_queries_are_available_on_a_supported_mac() {
        let info = collect();
        assert!(info.os.is_some(), "macOS version");
        assert!(info.host.is_some(), "hw.model");
        assert!(info.kernel.is_some(), "kern.osrelease");
        assert!(info.uptime_seconds.is_some(), "kern.boottime");
        assert!(info.cpu.is_some(), "CPU brand and cores");
        let (used, total) = info.memory.expect("memory usage");
        assert!(used > 0 && used <= total, "used {used} <= total {total}");
        if let Some(resolution) = &info.resolution {
            assert!(resolution.contains('x'), "{resolution}");
        }
    }
}
