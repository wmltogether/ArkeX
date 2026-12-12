#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod unported;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use macos::popup;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(crate) use unported::popup;
#[cfg(windows)]
pub(crate) use windows::popup;

#[cfg(target_os = "linux")]
pub(crate) use linux::popup;

#[cfg(target_os = "linux")]
pub(crate) use linux::chrome;
