//! Component pins shared by the runtime and the release packer.
pub const DRIVER_VERSION: &str = "1.64.0";
pub const NODE_VERSION: &str = "24.21.0";
/// Minimum supported GNU libc ABI (major, minor), not the build host's version.
pub const LINUX_MINIMUM_GLIBC: [u16; 2] = [2, 31];
pub const LINUX_CHROME: &str = "156.0.8078.79";
pub const WINDOWS_CHROME: &str = "156.0.8078.80";
pub const WINDOWS_RETAIL: &str = include_str!("../distribution/windows-chrome.json");
pub const STORE_ID: &str = "ddkjiahejlhfcafbddmgiahcphecmpfh";
