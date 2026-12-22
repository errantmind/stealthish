//! A staged release never edits the selected installation. A journal and four
//! same-filesystem renames retain the exact previous profile and launcher.
use crate::{acquire, browser::Browser, config::Config, data::*, ownership::ProfileLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub const MARKER: &str = "state/maintenance-in-progress.json";
const PREVIOUS: &str = "state/native-previous.json";
const LAUNCHER: &str = if cfg!(windows) {
    "stealthish.cmd"
} else {
    "stealthish"
};
const SAVED: [&str; 4] = ["profile", "state/blocker.json", "config.toml", LAUNCHER];

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Journal {
    native_transaction: u8,
    backup: String,
    candidate: String,
    previous: Option<String>,
    present: [bool; 4],
}
fn closed(root: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        match fs::symlink_metadata(root.join("profile/SingletonLock")) {
            Ok(_) => return Err(Fault("PROFILE_BUSY")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(Fault("FILE_ERROR")),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        match fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(0)
            .open(root.join("profile/lockfile"))
        {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(_) => return Err(Fault("PROFILE_BUSY")),
        }
    }
    Ok(())
}
fn copy_profile(saved: &Path, profile: &Path) -> Result<()> {
    use walkdir::WalkDir;
    let mut total = 0u64;
    let entries = WalkDir::new(saved)
        .follow_links(false)
        .max_open(16)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() != 2 {
                return true;
            }
            let parent = e
                .path()
                .parent()
                .and_then(Path::file_name)
                .and_then(|v| v.to_str())
                .unwrap_or("");
            !(matches!(
                e.file_name().to_str(),
                Some("Cache" | "GPUCache" | "Code Cache")
            ) && (parent == "Default"
                || parent
                    .strip_prefix("Profile ")
                    .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))))
        });
    for (index, entry) in entries.enumerate() {
        let entry = entry.map_err(|_| Fault("BACKUP_FAILED"))?;
        if index >= 300_000 || entry.depth() > 80 {
            return Err(Fault("BACKUP_LIMIT"));
        }
        let target = profile.join(entry.path().strip_prefix(saved).expect("walked profile"));
        let ty = entry.file_type();
        if ty.is_dir() {
            private_dir(&target)?;
        } else if ty.is_file() {
            let n = entry.metadata().map_err(|_| Fault("BACKUP_FAILED"))?.len();
            total = total
                .checked_add(n)
                .filter(|n| *n <= 64 * 1024 * 1024 * 1024)
                .ok_or(Fault("BACKUP_LIMIT"))?;
            if fs::copy(entry.path(), &target)? != n {
                return Err(Fault("BACKUP_FAILED"));
            }
        } else {
            return Err(Fault("BACKUP_FAILED"));
        }
    }
    Ok(())
}
pub fn ready(root: &Path, name: &str, source: &str) -> Result<bool> {
    let dir = root.join("releases").join(release_id(name)?);
    let file = dir.join("manifest.json");
    if !file.is_file() {
        return Ok(false);
    }
    let manifest: Value = serde_json::from_slice(&read_small(&file, 16 * 1024 * 1024)?)?;
    // Chrome's signed framework points at the installed version. A changed
    // link must trigger repair before the new browser can open this profile.
    #[cfg(target_os = "macos")]
    {
        let framework = dir.join(
            "browser/Google Chrome.app/Contents/Frameworks/Google Chrome Framework.framework",
        );
        if !fs::read_link(framework.join("Versions/Current"))
            .is_ok_and(|path| path == Path::new(CHROME_VERSION))
            || !framework.join("Google Chrome Framework").is_file()
        {
            return Ok(false);
        }
    }
    Ok(manifest["nativeFormat"] == 1
        && manifest["platform"] == TARGET
        && manifest["appVersion"] == VERSION
        && manifest["release"] == name
        && manifest["browserVersion"] == CHROME_VERSION
        && manifest["driverName"] == crate::release::DRIVER_NAME
        && manifest["driverVersion"] == crate::release::DRIVER_VERSION
        && (source.is_empty() || manifest["source"] == source)
        && [
            PROGRAM,
            CHROME,
            NODE,
            "driver/package/cli.js",
            "driver/package/lib/coreBundle.js",
            "driver/package/lib/identity.cjs",
            "driver/package/lib/careful.cjs",
            #[cfg(windows)]
            "browser/Chrome-bin/initial_preferences",
            #[cfg(target_os = "linux")]
            "browser/extensions/ddkjiahejlhfcafbddmgiahcphecmpfh.json",
            #[cfg(target_os = "macos")]
            "browser/Google Chrome.app/Contents/Info.plist",
        ]
        .iter()
        .all(|p| dir.join(p).is_file()))
}
pub fn prepare(root: &Path, name: &str, source: &str, _: &ProfileLock) -> Result<()> {
    let releases = root.join("releases");
    private_dir(&releases)?;
    let dest = releases.join(release_id(name)?);
    if dest.try_exists()? {
        return Err(Fault("RELEASE_EXISTS"));
    }
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&releases)?;
    eprintln!("{{\"setup\":\"prepare-browser-and-driver\"}}");
    acquire::components(&root.join("downloads"), staging.path())?;
    let runtime = staging.path().join(PROGRAM);
    fs::copy(std::env::current_exe()?, &runtime)?;
    if digest(&runtime, 128 * 1024 * 1024)?.as_str() != source {
        return Err(Fault("CHECKSUM_FAILED"));
    }
    let manifest = json!({"nativeFormat":1,"platform":TARGET,"release":name,"appVersion":VERSION,"protocolVersion":1,"source":source,"browserVersion":CHROME_VERSION,"driverName":crate::release::DRIVER_NAME,"driverVersion":crate::release::DRIVER_VERSION});
    atomic_file(
        &staging.path().join("manifest.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    fs::rename(staging.path(), &dest)?;
    sync_directory(&releases)?;
    Ok(())
}

pub fn recover(root: &Path, lock: &ProfileLock, explicit: bool) -> Result<Value> {
    let _held = lock;
    closed(root)?;
    let marker = root.join(MARKER);
    let previous = root.join(PREVIOUS);
    let bytes = if marker.is_file() {
        read_small(&marker, 8192)?
    } else if explicit && previous.is_file() {
        read_small(&previous, 8192)?
    } else {
        return Err(Fault("NO_RECOVERY"));
    };
    let journal: Journal =
        serde_json::from_slice(&bytes).map_err(|_| Fault("MAINTENANCE_REQUIRED"))?;
    if journal.native_transaction != 1 || !journal.backup.starts_with("native-") {
        return Err(Fault("MAINTENANCE_REQUIRED"));
    }
    if let Some(name) = journal.previous.as_ref() {
        release_id(name)?;
    }
    release_id(&journal.candidate)?;
    let saved = root.join("recovery").join(release_id(&journal.backup)?);
    if !saved.is_dir() {
        return Err(Fault("BACKUP_FAILED"));
    }
    atomic_file(&marker, &bytes)?;
    let kept = saved.join("post-update");
    private_dir(&kept)?;
    for (index, name) in SAVED.iter().enumerate() {
        let live = root.join(name);
        let old = saved.join("original").join(name);
        let after = kept.join(name);
        // An original not yet moved (or already restored) remains live. A
        // missing original that should exist is never replaced by an empty one.
        if journal.present[index] && !old.try_exists()? {
            if !live.try_exists()? {
                return Err(Fault("BACKUP_FAILED"));
            }
            continue;
        }
        if live.try_exists()? {
            if after.try_exists()? {
                return Err(Fault("BACKUP_FAILED"));
            }
            private_dir(after.parent().expect("kept parent"))?;
            fs::rename(&live, &after)?;
        }
        if journal.present[index] {
            fs::rename(&old, live)?;
        }
    }
    if previous.is_file() && read_small(&previous, 8192)? == bytes {
        fs::remove_file(previous)?;
    }
    fs::remove_file(marker)?;
    sync_directory(&root.join("state"))?;
    Ok(json!({"code":"OK","release":journal.previous,"preservedState":kept}))
}

// Retire only proven former selections, not everything in releases/. A manually
// staged installation has no superseded profile backup and is never a candidate.
fn retire_superseded(root: &Path, current: &Journal, _lock: &ProfileLock) -> Result<()> {
    const MAX_ENTRIES: usize = 512;
    const MAX_PAIRS: usize = 8;
    #[derive(Deserialize)]
    struct Selection {
        release: String,
    }
    let real_directory = |path: &Path| -> Result<bool> {
        let info = fs::symlink_metadata(path)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if info.file_attributes() & 0x400 != 0 {
                return Ok(false);
            }
        }
        Ok(info.is_dir())
    };
    let generated = |suffix: &str| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let recovery = root.join("recovery");
    let releases = root.join("releases");
    if root.join(MARKER).try_exists()? || !real_directory(&recovery)? || !real_directory(&releases)?
    {
        return Err(Fault("MAINTENANCE_REQUIRED"));
    }
    // Inventory first. A retained post-update launcher can refer to an otherwise
    // obsolete executable. Never infer a safe deletion from a partial inventory.
    let mut keep = Vec::with_capacity(2 * MAX_ENTRIES + 2);
    keep.push(current.candidate.clone());
    keep.extend(current.previous.iter().cloned());
    let mut pairs = Vec::with_capacity(MAX_ENTRIES);
    for (index, entry) in fs::read_dir(&recovery)?.enumerate() {
        if index >= MAX_ENTRIES {
            return Err(Fault("BACKUP_LIMIT"));
        }
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name == current.backup || !name.strip_prefix("native-").is_some_and(generated) {
            continue;
        }
        let dir = entry.path();
        if !real_directory(&dir)? {
            continue;
        }
        let archived = dir.join("post-update").try_exists()?
            || dir.join(".keep").try_exists()?
            || fs::read_dir(&dir)?.take(2).count() != 1;
        for part in ["post-update", "original"] {
            let saved = dir.join(part);
            if !saved.try_exists()? || !real_directory(&saved)? {
                continue;
            }
            let path = saved.join("config.toml");
            if !path.try_exists()? {
                // First installation has no previous selection and usually an empty backup.
                if !archived && part == "original" && fs::read_dir(&saved)?.next().is_none() {
                    pairs.push((dir.clone(), None));
                }
                continue;
            }
            let raw = read_small(&path, 32768)?;
            let selected: Selection =
                toml::from_str(str::from_utf8(&raw).map_err(|_| Fault("INVALID_CONFIG"))?)
                    .map_err(|_| Fault("INVALID_CONFIG"))?;
            let release = selected.release;
            release_id(&release)?;
            if archived
                || !saved.join(LAUNCHER).is_file()
                || !saved.join("state/blocker.json").is_file()
            {
                keep.push(release);
            } else {
                pairs.push((dir.clone(), Some(release)));
            }
        }
    }
    let mut retired = 0;
    for (dir, release) in pairs {
        if retired == MAX_PAIRS {
            break;
        }
        let Some(name) = release else {
            fs::remove_dir(dir.join("original"))?;
            fs::remove_dir(dir)?;
            retired += 1;
            continue;
        };
        if keep.iter().any(|id| id.eq_ignore_ascii_case(&name)) {
            continue;
        }
        let Some((version, id)) = name
            .strip_prefix("native-")
            .and_then(|v| v.rsplit_once('-'))
        else {
            continue;
        };
        if !generated(id) {
            continue;
        }
        let release = releases.join(&name);
        if !release.try_exists()?
            || !real_directory(&release)?
            || release.join(".keep").try_exists()?
        {
            continue;
        }
        let manifest: Value =
            serde_json::from_slice(&read_small(&release.join("manifest.json"), 16384)?)?;
        if manifest["nativeFormat"] != 1
            || manifest["release"] != name
            || manifest["platform"] != TARGET
            || manifest["appVersion"] != version
        {
            continue;
        }
        // Delete only the known snapshot tree. Do not recurse into extra siblings.
        fs::remove_dir_all(dir.join("original"))?;
        fs::remove_dir(dir)?;
        fs::remove_dir_all(release)?;
        retired += 1;
    }
    Ok(())
}

pub async fn activate(root: &Path, name: &str, source: &str, lock: &ProfileLock) -> Result<()> {
    let marker = root.join(MARKER);
    if marker.try_exists()? {
        return Err(Fault("MAINTENANCE_REQUIRED"));
    }
    closed(root)?;
    if !ready(root, name, source)? {
        return Err(Fault("RELEASE_INVALID"));
    }
    let old = if root.join("config.toml").try_exists()? {
        Some(Config::load(root)?)
    } else {
        None
    };
    if let Some(config) = &old {
        if config.release == name {
            return Err(Fault("RELEASE_EXISTS"));
        }
        let metadata: Value = serde_json::from_slice(&read_small(
            &root
                .join("releases")
                .join(&config.release)
                .join("manifest.json"),
            16 * 1024 * 1024,
        )?)?;
        let version = |v: &str| -> Result<[u32; 4]> {
            let mut parts = v.split('.');
            let mut fields = [0; 4];
            for field in &mut fields {
                *field = parts
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or(Fault("RELEASE_INVALID"))?;
            }
            if parts.next().is_some() {
                return Err(Fault("RELEASE_INVALID"));
            }
            Ok(fields)
        };
        if version(
            metadata["browserVersion"]
                .as_str()
                .ok_or(Fault("RELEASE_INVALID"))?,
        )? > version(CHROME_VERSION)?
        {
            return Err(Fault("PROFILE_DOWNGRADE_BLOCKED"));
        }
        let blocker: Value =
            serde_json::from_slice(&read_small(&root.join("state/blocker.json"), 8192)?)?;
        if blocker["id"] != STORE_ID || blocker["provider"] != "store" {
            return Err(Fault("BLOCKER_PROVIDER_CHANGED"));
        }
    } else if root.join("profile").try_exists()?
        && fs::read_dir(root.join("profile"))?.next().is_some()
    {
        return Err(Fault("INVALID_CONFIG"));
    }
    let initialize = old.is_none();
    let previous = old.as_ref().map(|c| c.release.clone());
    let mut config = old.unwrap_or_default();
    config.release = name.into();
    let backup = format!("native-{}", identifier()?);
    let original = root.join("recovery").join(&backup).join("original");
    private_dir(&original)?;
    let mut present = [false; 4];
    for (index, name) in SAVED.iter().enumerate() {
        let path = root.join(name);
        present[index] = path.try_exists()?;
        if present[index] && fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(Fault("BACKUP_FAILED"));
        }
    }
    let journal = Journal {
        native_transaction: 1,
        backup,
        candidate: name.into(),
        previous,
        present,
    };
    let bytes = serde_json::to_vec(&journal)?;
    atomic_file(&marker, &bytes)?;
    let activation: Result<()> = async {
        eprintln!("{{\"setup\":\"back-up-saved-profile\"}}");
        for (index, item) in SAVED.iter().enumerate() {
            if present[index] {
                let saved = original.join(item);
                private_dir(saved.parent().expect("original parent"))?;
                fs::rename(root.join(item), &saved)?;
            }
        }
        if present[0] {copy_profile(&original.join("profile"), &root.join("profile"))?;}
        config.rendering = "native".into();
        let contents = toml::to_string(&config).map_err(|_| Fault("INVALID_CONFIG"))?;
        atomic_file(&root.join("config.toml"), contents.as_bytes())?;

        eprintln!("{{\"setup\":\"start-browser-and-check-filtering\"}}");
        config.headless = true;
        let browser = Browser::open(root, &config, true, initialize).await?;
        let receipt = serde_json::to_vec(&browser.blocker)?;
        browser.close().await?;
        atomic_file(&root.join("state/blocker.json"), &receipt)?;

        // This path belongs to the existing installation. A previously saved
        // Python launcher stays with its profile and works again after recovery.
        let launcher = root.join(LAUNCHER);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let contents = format!("#!/bin/sh\nroot=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd -P) || exit 2\nexec \"$root/releases/{name}/stealthish\" \"$@\" --data-dir \"$root\"\n");
            atomic_file(&launcher, contents.as_bytes())?;
            fs::set_permissions(launcher, fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(windows)]
        {
            let contents = format!("@echo off\r\nsetlocal DisableDelayedExpansion\r\n\"%~dp0releases\\{name}\\stealthish.exe\" %* --data-dir \"%~dp0.\"\r\nexit /b %errorlevel%\r\n");
            atomic_file(&launcher, contents.as_bytes())?;
        }
        atomic_file(&root.join(PREVIOUS), &bytes)?;
        fs::remove_file(&marker)?;
        sync_directory(&root.join("state"))?;
        Ok(())
    }.await;
    if activation.is_err() && marker.exists() {
        recover(root, lock, false)?;
    }
    activation?;
    // Cleanup is outside the committed activation. Failure must not roll it back.
    if let Err(fault) = retire_superseded(root, &journal, lock) {
        eprintln!(
            "{{\"setup\":\"retention-incomplete\",\"code\":\"{}\"}}",
            fault.0
        );
    }
    Ok(())
}
