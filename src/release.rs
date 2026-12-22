//! Component pins and checksums shared by the runtime and the release packer.
use arrayvec::ArrayString;
use sha2::{Sha256, digest::Output};
use std::fmt::Write;

/// Render the release checksum without allocating or dropping leading zeros.
pub fn sha256_hex(digest: &Output<Sha256>) -> ArrayString<64> {
    let mut text = ArrayString::new();
    write!(text, "{digest:x}").expect("SHA-256 fits 64 hex digits");
    text
}

pub const DRIVER_NAME: &str = "patchright-core";
pub const DRIVER_VERSION: &str = "1.64.3";
pub const NODE_VERSION: &str = "24.21.0";
/// Minimum supported GNU libc ABI (major, minor), not the build host's version.
pub const LINUX_MINIMUM_GLIBC: [u16; 2] = [2, 31];
// macOS 15 is Darwin 24. The two number lines diverge after macOS 15.
pub const MACOS_MINIMUM_MAJOR: u32 = 15;
pub const DARWIN_MINIMUM_MAJOR: u32 = 24;
pub const LINUX_TARGET: &str = "linux-x64";
pub const WINDOWS_TARGET: &str = "win32-x64";
pub const MACOS_TARGET: &str = "darwin-arm64";
pub const LINUX_CHROME: &str = "158.0.8127.107";
pub const WINDOWS_CHROME: &str = "158.0.8127.108";
pub const MACOS_CHROME: &str = "159.0.8154.113";
#[cfg(any(target_os = "macos", feature = "packaging"))]
#[derive(serde::Deserialize)]
pub struct DiskImage<'a> {
    version: &'a str,
    pub url: &'a str,
    pub sha256: &'a str,
    pub size: u64,
}

#[cfg(any(target_os = "macos", feature = "packaging"))]
pub fn macos_image() -> crate::Result<DiskImage<'static>> {
    let image: DiskImage<'_> =
        serde_json::from_str(include_str!("../distribution/macos-chrome.json"))?;
    if image.version != MACOS_CHROME
        || !image
            .url
            .starts_with("https://dl.google.com/release2/chrome/")
        || !image
            .url
            .ends_with(&format!("/GoogleChrome-{MACOS_CHROME}.dmg"))
        || image.size == 0
        || image.sha256.len() != 64
        || !image.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(crate::Fault("RELEASE_INVALID"));
    }
    Ok(image)
}
pub const WINDOWS_RETAIL: &str = include_str!("../distribution/windows-chrome.json");
pub const STORE_ID: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";
