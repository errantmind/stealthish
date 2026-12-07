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
pub const LINUX_CHROME: &str = "158.0.8127.107";
pub const WINDOWS_CHROME: &str = "158.0.8127.108";
pub const WINDOWS_RETAIL: &str = include_str!("../distribution/windows-chrome.json");
pub const STORE_ID: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";
