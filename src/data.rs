//! Shared limits, private storage, and protocol errors. Never include page data in errors.
use arrayvec::ArrayString;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

// Use ordinary drive paths when possible. Chrome, PowerShell 5.1 and Node
// must all be able to consume the same path that Rust resolved.
#[cfg(windows)]
pub use dunce::canonicalize;
#[cfg(unix)]
pub use std::fs::canonicalize;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(target_os = "linux")]
pub use crate::release::{LINUX_CHROME as CHROME_VERSION, LINUX_TARGET as TARGET};
#[cfg(target_os = "macos")]
pub use crate::release::{MACOS_CHROME as CHROME_VERSION, MACOS_TARGET as TARGET};
#[cfg(windows)]
pub use crate::release::{WINDOWS_CHROME as CHROME_VERSION, WINDOWS_TARGET as TARGET};
#[cfg(target_os = "linux")]
pub const CHROME: &str = "browser/chrome";
#[cfg(windows)]
pub const CHROME: &str = "browser/Chrome-bin/chrome.exe";
#[cfg(target_os = "macos")]
pub const CHROME: &str = "browser/Google Chrome.app/Contents/MacOS/Google Chrome";
pub const PROGRAM: &str = if cfg!(windows) {
    "stealthish.exe"
} else {
    "stealthish"
};
pub const NODE: &str = if cfg!(windows) {
    "driver/node.exe"
} else {
    "driver/node"
};
pub use crate::release::STORE_ID;
pub const STORE_URL: &str = "https://clients2.google.com/service/update2/crx";
pub const ENGINES: &str = include_str!("../distribution/search-engines.json");
pub const FULL_TEXT_BYTES: usize = 8_000_000;

#[derive(Clone, Copy, Debug)]
pub struct Fault(pub &'static str);
pub type Result<T> = std::result::Result<T, Fault>;
impl std::fmt::Display for Fault {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}: {}", self.0, self.message())
    }
}
impl std::error::Error for Fault {}
impl Fault {
    pub fn message(self) -> &'static str {
        match self.0 {
            "AUTH_REQUIRED" => {
                "The document returned HTTP 401. Inspect the current tab before assuming sign-in is necessary."
            }
            "CONSENT_REQUIRED" => {
                "The page shows a consent prompt. The content may already be visible."
            }
            "VERIFICATION_PENDING" => {
                "Verification is loading on the existing page. Wait without sending input or repeating the request."
            }
            "CHALLENGE_REQUIRED" => {
                "This page requests verification. Inspect the current image before acting."
            }
            "VERIFICATION_EXHAUSTED" => {
                "The verification budget is exhausted. Ask the user; do not start another attempt."
            }
            "VERIFICATION_FAILED" => {
                "Verification failed or the page changed to another restriction. Ask the user; do not retry."
            }
            "STALE_VERIFICATION" => {
                "This encounter is no longer active on this tab. No input was sent."
            }
            "UNSUPPORTED" => "This input operation is not supported. No retry was made.",
            "ELEMENT_DISABLED" => "The field is disabled. Check its state before entering text.",
            "ELEMENT_READ_ONLY" => "The field is read-only. Choose an editable field.",
            "ELEMENT_NOT_EDITABLE" => {
                "The target does not accept fill. Use an editable field or keyboard controls."
            }
            "ELEMENT_NOT_FOUND" => {
                "The selector did not match an element. Refresh the controls or snapshot."
            }
            "NATIVE_OPTION" => {
                "This native option has no separate click target. Use arrow keys on the parent control. If its menu is open, confirm with Enter."
            }
            "TARGET_NOT_READY" => {
                "The target did not become actionable. Check the current controls, visibility and any covering elements."
            }
            "AMBIGUOUS_TARGET" => {
                "The selector matched multiple elements. Use a single control reference."
            }
            "INVALID_SELECTOR" => {
                "The selector is invalid. Use a current reference or correct the selector."
            }
            "INPUT_FOCUS_LOST" => {
                "The target changed or did not keep focus. Inspect the current field before continuing."
            }
            "INVALID_FIELD_VALUE" => "The value is not valid for this field type or range.",
            "INVALID_KEY" => "The driver did not recognize that key. Check the key name.",
            "NAVIGATION_FAILED" => {
                "Chrome could not load the destination. Check the URL and connection."
            }
            "TAB_CLOSED" => "The browser target closed. List tabs to find an open page.",
            "DRIVER_DISCONNECTED" => {
                "The browser driver disconnected. Check the session before continuing."
            }
            "BROWSER_START_FAILED" => {
                "The browser process could not start. Check the selected installation."
            }
            "BROWSER_ERROR" => {
                "The browser driver returned an unclassified error. Inspect the tab before continuing."
            }
            "INVALID_OBSERVATION" => {
                "The browser returned an invalid observation. Check the current tab with a different view."
            }
            "RATE_LIMITED" => {
                "The site rate-limited this request. Do not repeat it. Other sites remain available."
            }
            "NO_PENDING_PAUSE" => {
                "No outstanding pause belongs to this tab. No page was inspected."
            }
            "HANDOFF_NOT_READY" => {
                "The paused document is no longer current or is not ready. Its site pause was retained."
            }
            "ACCESS_DENIED" => "The site denied access. The request was not repeated.",
            "BLOCKER_NOT_INSTALLED" => {
                "The official Store blocker is missing. Existing profile preferences were preserved."
            }
            "BLOCKER_DISABLED" => {
                "The Store blocker is disabled. User and policy decisions were preserved."
            }
            "BLOCKER_POLICY_SOURCE" => "Chrome did not register the official Store package.",
            "BLOCKER_POLICY_DENIED" => {
                "Chrome policy denies the Store package. No policy was changed."
            }
            "BLOCKER_PERMISSIONS" => {
                "The Store blocker does not have the required host permissions."
            }
            "BLOCKER_UNAVAILABLE" => {
                "The required blocker settings or effective filtering check failed."
            }
            "BLOCKER_SETUP_REQUIRED" => {
                "The private profile has no blocker setup receipt. Restore its matching backup."
            }
            "BLOCKER_PROVIDER_CHANGED" => {
                "The prior blocker is not the official Store installation. The original profile was preserved."
            }
            "BLOCKER_POLICY_UNAVAILABLE" => "Chrome did not return a usable extension policy.",
            "BLOCKER_SETTINGS_UNAVAILABLE" => {
                "Chrome could not read the Store blocker registration or settings."
            }
            "BLOCKER_STORE_TIMEOUT" => {
                "Chrome did not finish installing the Store blocker before the deadline."
            }
            "INCOMPATIBLE_DRIVER" => {
                "The private driver does not match the reviewed release or patch layout."
            }
            "IDENTITY_INVALID" => {
                "Chrome identity calibration or target initialization failed. Browsing was not accepted."
            }
            "BROWSER_LAUNCH_POLICY" => {
                "Setup could not confirm that the driver preserves Chrome's third-party storage isolation."
            }
            "PROFILE_DOWNGRADE_BLOCKED" => {
                "The selected browser is older than the browser that last opened this profile."
            }
            "CHROME_PROFILE_BUSY" => "Close the browser before activating a release.",
            "RECOVERY_CONFIRMATION_REQUIRED" => {
                "Recovery restores an older profile. Specify --accept-data-loss to proceed."
            }
            "PROFILE_BUSY" => "Another process owns the profile.",
            "MANUAL_ACCESS" => "The browser is under manual control.",
            "MAINTENANCE_REQUIRED" => "Maintenance has not finished. Run ensure or recover.",
            "INVALID_CONFIG" => "The selected configuration is invalid.",
            "TLS_TRUST_UNAVAILABLE" => "Setup could not load the host certificate store.",
            "DOWNLOAD_FAILED" => "A required component could not be downloaded.",
            "ATTACHMENT_FAILED" => "Chrome did not complete the download. No file was saved.",
            "ATTACHMENT_LIMIT" => {
                "The download exceeds the 32 MiB artifact limit. No file was saved."
            }
            "CHECKSUM_FAILED" => "The component did not match the selected release digest.",
            "MACOS_IMAGE_MOUNT" => {
                "macOS could not mount the verified Chrome disk image read-only."
            }
            "MACOS_IMAGE_DETACH" => "macOS could not detach the private Chrome disk image.",
            "MACOS_BUNDLE_COPY" => "macOS could not copy the private Chrome application bundle.",
            "MACOS_BUNDLE_SIGNATURE" => {
                "macOS could not verify the signatures of Chrome and its bundled components."
            }
            "MACOS_BUNDLE_IDENTITY" => {
                "macOS could not confirm the Google signing team and Chrome application ID."
            }
            "MACOS_BUNDLE_ARCH" => "macOS could not verify the ARM64 executable in Chrome.",
            "MACOS_BUNDLE_VERSION" => {
                "The signed Chrome version is missing, unreadable or different from the release pin."
            }
            "MACOS_LAUNCH_POLICY" => {
                "Chrome did not retain the expected Keychain and private updater settings."
            }
            "INVALID_REQUEST" => "The request is not valid for this operation.",
            "CANCELLED" => "The operation was cancelled and was not retried.",
            "TIMEOUT" => "The operation exceeded its deadline and was not retried.",
            "PAGE_UNRESPONSIVE" => {
                "Chrome did not answer a page-state check within 5 seconds. Inspect the tab later."
            }
            "EXTRACTION_TIMEOUT" => "Text extraction exceeded its 10-second limit.",
            "SNAPSHOT_TIMEOUT" => "Snapshot collection exceeded its 10-second limit.",
            "SCREENSHOT_TIMEOUT" => "Image capture exceeded its 10-second limit.",
            "OBSERVATION_TIMEOUT" => {
                "The observation, including access checks and validation, exceeded 15 seconds."
            }
            "HTTP_DOCUMENT_REJECTED" => {
                "Chrome did not display the HTTP response. No request was repeated."
            }
            "DOCUMENT_NODE_LIMIT" => {
                "Reached 50,000 document nodes. Use the partial outline, find or viewport instead."
            }
            "DOCUMENT_TEXT_LIMIT" => {
                "Reached 2 million visible text units. Use the partial outline, find or viewport instead."
            }
            "DOCUMENT_HTML_LIMIT" => {
                "Filtered markup exceeds 2 million units. Use an outline or a narrower selection."
            }
            "RAW_HTML_LIMIT" => "Raw HTML exceeds 2 million units. Read without includeHtml.",
            "CONTENT_LIMIT" => {
                "The observation exceeds its collection limit. Request a smaller view."
            }
            "DOCUMENT_LOADING" => {
                "The document is still changing. Observe the current tab later; do not repeat the action."
            }
            "TAB_NOT_FOUND" => "That tab is no longer open in this browser session.",
            "STALE_REFERENCE" => {
                "The reference expired. Observe the current page again before using a reference."
            }
            "NOT_A_HEADING" => {
                "Section reads need a heading reference. Use an element read for other targets."
            }
            "STALE_IMAGE" => "Take a new viewport screenshot before using these coordinates.",
            _ => "The operation did not complete.",
        }
    }
}
impl From<std::io::Error> for Fault {
    fn from(_: std::io::Error) -> Self {
        Self("FILE_ERROR")
    }
}
impl From<serde_json::Error> for Fault {
    fn from(_: serde_json::Error) -> Self {
        Self("INVALID_DATA")
    }
}
impl From<playwright_rs::Error> for Fault {
    fn from(error: playwright_rs::Error) -> Self {
        use playwright_rs::Error;
        let mut cause = &error;
        for _ in 0..8 {
            let Error::Context(_, inner) = cause else {
                break;
            };
            cause = inner;
        }
        let message = match cause {
            Error::Timeout(_) | Error::NavigationTimeout { .. } => return Self("TIMEOUT"),
            Error::TargetClosed { .. } => return Self("TAB_CLOSED"),
            Error::ServerNotFound
            | Error::DriverMisconfigured(_)
            | Error::LaunchFailed(_)
            | Error::BrowserNotInstalled { .. } => {
                return Self("BROWSER_START_FAILED");
            }
            Error::ConnectionFailed(_) | Error::ChannelClosed | Error::TransportError(_) => {
                return Self("DRIVER_DISCONNECTED");
            }
            Error::ElementNotFound(_) => return Self("ELEMENT_NOT_FOUND"),
            Error::InvalidArgument(_) => return Self("INVALID_REQUEST"),
            Error::ProtocolError(message) | Error::ServerError(message) => message,
            _ => return Self("BROWSER_ERROR"),
        };
        // The driver appends stack traces, selector text and sometimes input values.
        // Translate known first-line causes. Never echo arbitrary driver or page text.
        let line = message.lines().next().unwrap_or_default().trim();
        let line = line.split(" [selector: ").next().expect("first segment");
        let reason = line.strip_prefix("Error: ").unwrap_or(line);
        match reason {
            "ELEMENT_DISABLED" => Self("ELEMENT_DISABLED"),
            "ELEMENT_READ_ONLY" => Self("ELEMENT_READ_ONLY"),
            "ELEMENT_NOT_EDITABLE" => Self("ELEMENT_NOT_EDITABLE"),
            "NATIVE_OPTION" => Self("NATIVE_OPTION"),
            "TARGET_NOT_READY" => Self("TARGET_NOT_READY"),
            reason if reason.starts_with("UNSUPPORTED:") => Self("UNSUPPORTED"),
            reason if reason.starts_with("strict mode violation:") => Self("AMBIGUOUS_TARGET"),
            reason
                if reason.starts_with("Selector ")
                    && reason.ends_with("does not match any element") =>
            {
                Self("ELEMENT_NOT_FOUND")
            }
            reason
                if reason.starts_with("Unknown engine ")
                    || reason.contains("while parsing css selector") =>
            {
                Self("INVALID_SELECTOR")
            }
            reason if reason.starts_with("Input target ") => Self("INPUT_FOCUS_LOST"),
            reason if reason.starts_with("Unknown key:") => Self("INVALID_KEY"),
            "Invalid slider value or bounds"
            | "Unsupported field or malformed native date/time value"
            | "Cannot type text into input[type=number]" => Self("INVALID_FIELD_VALUE"),
            reason if reason.starts_with("net::ERR_") => Self("NAVIGATION_FAILED"),
            _ => Self("BROWSER_ERROR"),
        }
    }
}
impl From<crate::ownership::OwnershipError> for Fault {
    fn from(error: crate::ownership::OwnershipError) -> Self {
        match error {
            crate::ownership::OwnershipError::Busy => Self("PROFILE_BUSY"),
            _ => Self("INVALID_CONFIG"),
        }
    }
}

pub fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    let info = fs::symlink_metadata(path)?;
    if !info.is_dir() || info.file_type().is_symlink() {
        return Err(Fault("INVALID_CONFIG"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if info.uid() != rustix::process::getuid().as_raw() {
            return Err(Fault("INVALID_CONFIG"));
        }
        if info.mode() & 0o777 != 0o700 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return Err(Fault("INVALID_CONFIG"));
        }
    }
    Ok(())
}
pub fn identifier() -> Result<ArrayString<32>> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| Fault("SYSTEM_ERROR"))?;
    let mut id = ArrayString::new();
    write!(id, "{:032x}", u128::from_be_bytes(bytes)).expect("128-bit ID fits 32 hex digits");
    Ok(id)
}
pub fn read_small(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > maximum as u64 {
        return Err(Fault("FILE_LIMIT"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)?
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err(Fault("FILE_LIMIT"));
    }
    Ok(bytes)
}
pub fn atomic_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(Fault("INVALID_CONFIG"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|_| Fault("FILE_ERROR"))?;
    sync_directory(parent)
}
pub fn sync_directory(path: &Path) -> Result<()> {
    // Sync the directory entry after a rename. On Apple, File::sync_all uses
    // F_FULLFSYNC; reserve that for the file contents written above.
    #[cfg(unix)]
    rustix::fs::fsync(File::open(path)?).map_err(std::io::Error::from)?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}
pub fn digest(path: &Path, bytes_max: u64) -> Result<ArrayString<64>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > bytes_max {
        return Err(Fault("FILE_LIMIT"));
    }
    let mut sha = Sha256::new();
    let bytes = std::io::copy(&mut File::open(path)?.take(bytes_max + 1), &mut sha)?;
    if bytes != meta.len() {
        return Err(Fault("FILE_ERROR"));
    }
    Ok(crate::release::sha256_hex(&sha.finalize()))
}
pub fn release_id(id: &str) -> Result<&str> {
    if !(1..=80).contains(&id.len())
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err(Fault("RELEASE_INVALID"));
    }
    Ok(id)
}
pub fn default_root() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("PI_STEALTHISH_DATA_DIR") {
        let p = PathBuf::from(path);
        if !p.is_absolute() {
            return Err(Fault("INVALID_CONFIG"));
        }
        return Ok(p);
    }
    #[cfg(target_os = "linux")]
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".local/share")))
        .map(|base| base.join("stealthish"));
    #[cfg(target_os = "macos")]
    let root = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/Stealthish"));
    #[cfg(windows)]
    let root = std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("Stealthish"));
    root.ok_or(Fault("INVALID_CONFIG"))
}
pub struct Artifacts {
    path: PathBuf,
    base: usize,
}
impl Artifacts {
    pub fn new(root: &Path) -> Result<Self> {
        let mut path = root.join("artifacts");
        private_dir(&path)?;
        let base = path.as_os_str().len();
        path.reserve(100);
        Ok(Self { path, base })
    }
    pub fn save(&mut self, bytes: &[u8], suffix: &str) -> Result<Value> {
        assert!(matches!(suffix, "html" | "txt" | "md" | "png"));
        self.store(suffix, bytes.len() as u64, |file| {
            file.write_all(bytes).map_err(Fault::from)
        })
    }
    pub fn save_download(&mut self, path: &Path) -> Result<Value> {
        // The driver owns a temporary file. Never use a server-supplied name as a local path.
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(Fault("ATTACHMENT_FAILED"));
        }
        let length = meta.len();
        self.store("download", length, |file| {
            let copied = std::io::copy(&mut File::open(path)?.take(length + 1), file)?;
            if copied != length {
                return Err(Fault("ATTACHMENT_FAILED"));
            }
            Ok(())
        })
    }
    fn store(
        &mut self,
        suffix: &str,
        length: u64,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<Value> {
        assert_eq!(self.path.as_os_str().len(), self.base);
        if length > 32 * 1024 * 1024 {
            return Err(Fault(if suffix == "download" {
                "ATTACHMENT_LIMIT"
            } else {
                "CONTENT_LIMIT"
            }));
        }
        let mut name = ArrayString::<48>::new();
        name.push_str(&identifier()?);
        name.push('.');
        name.push_str(suffix);
        self.path.push(name.as_str());
        let outcome = (|| {
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&self.path)?;
            if let Err(error) = write(&mut file) {
                drop(file);
                let _ = fs::remove_file(&self.path);
                return Err(error);
            }
            Ok(json!({"path":self.path,"format":suffix,"bytes":length}))
        })();
        assert!(self.path.pop());
        outcome
    }
}
pub fn http_url(s: &str) -> Result<url::Url> {
    if s.len() > 16_384 || s.bytes().any(|c| c <= 32) {
        return Err(Fault("INVALID_REQUEST"));
    }
    let url = url::Url::parse(s).map_err(|_| Fault("INVALID_REQUEST"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Fault("INVALID_REQUEST"));
    }
    Ok(url)
}
