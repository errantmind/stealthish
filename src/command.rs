use crate::{config::Config, data::*, install, ownership::ProfileLock};
use arrayvec::ArrayString;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

// Only running Chrome or checking it during activation needs an event loop.
fn browser_runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()?)
}

fn start() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() > 22 {
        return Err(Fault("INVALID_REQUEST"));
    }
    let mut args = args.iter();
    let command = args.next().and_then(|v| v.to_str()).unwrap_or("status");
    if matches!(command, "-h" | "--help" | "help") {
        println!(
            "Stealthish {VERSION}\n\nUsage: stealthish COMMAND [--data-dir ABSOLUTE_PATH]\n\n  ensure                       Install, repair, or reuse this release\n  run [--headed]               Serve JSON lines; headed mode is for manual use\n  status                       Show the selected release without opening Chrome\n  prepare --release ID         Stage this executable and its components\n  activate --release ID        Select the staged release and back up the profile\n  recover --accept-data-loss   Restore the matching prior release and profile"
        );
        return Ok(());
    }
    if command == "--build-id" {
        println!("{}", crate::BUILD_ID);
        return Ok(());
    }
    if command == "--version" {
        println!("stealthish {VERSION}");
        return Ok(());
    }
    let (mut root, mut name, mut pin, mut manifest, mut mode) = (None, None, None, None, None);
    let (mut headed, mut parent_pipe, mut confirmed) = (false, false, false);
    while let Some(key) = args.next() {
        match key.to_str() {
            Some("--data-dir") if root.is_none() => {
                root = Some(PathBuf::from(args.next().ok_or(Fault("INVALID_REQUEST"))?))
            }
            Some("--release") if name.is_none() => {
                name = Some(
                    release_id(
                        args.next()
                            .and_then(|v| v.to_str())
                            .ok_or(Fault("INVALID_REQUEST"))?,
                    )?
                    .to_owned(),
                )
            }
            Some("--manifest") if manifest.is_none() => {
                manifest = Some(PathBuf::from(args.next().ok_or(Fault("INVALID_REQUEST"))?))
            }
            Some("--sha256") if pin.is_none() => {
                pin = Some(
                    args.next()
                        .and_then(|v| v.to_str())
                        .ok_or(Fault("INVALID_REQUEST"))?,
                )
            }
            Some("--tab-policy") if mode.is_none() => {
                mode = Some(
                    args.next()
                        .and_then(|v| v.to_str())
                        .filter(|v| matches!(*v, "strict" | "lru"))
                        .ok_or(Fault("INVALID_REQUEST"))?,
                )
            }
            Some("--headed") => headed = true,
            Some("--parent-pipe") => parent_pipe = true,
            Some("--accept-data-loss") => confirmed = true,
            _ => return Err(Fault("INVALID_REQUEST")),
        }
    }
    if !matches!(
        command,
        "prepare" | "activate" | "ensure" | "recover" | "status" | "run"
    ) {
        return Err(Fault("INVALID_REQUEST"));
    }
    let root = root.map(Ok).unwrap_or_else(default_root)?;
    if !root.is_absolute() || root.file_name().is_none() {
        return Err(Fault("INVALID_CONFIG"));
    }
    if ["ensure", "prepare"].contains(&command) {
        private_dir(&root)?;
    }
    let root = canonicalize(root)?;
    let identity = || -> Result<ArrayString<64>> {
        match (manifest.as_ref(), pin) {
            (None, None) => digest(&env::current_exe()?, 128 * 1024 * 1024),
            (Some(file), Some(sum)) => {
                if sum.len() != 64 || digest(file, 1024 * 1024)?.as_str() != sum {
                    return Err(Fault("RELEASE_INVALID"));
                }
                let record: Value = serde_json::from_slice(&read_small(file, 1024 * 1024)?)?;
                let target = &record["targets"][TARGET];
                let hash = target["app"]["sha256"]
                    .as_str()
                    .ok_or(Fault("RELEASE_INVALID"))?;
                if record["schemaVersion"] != 2
                    || record["protocolVersion"] != 1
                    || record["appVersion"] != VERSION
                    || record["driver"]["name"] != crate::release::DRIVER_NAME
                    || record["driver"]["version"] != crate::release::DRIVER_VERSION
                    || record["driver"]["node"] != crate::release::NODE_VERSION
                    || record["blocker"]["id"] != STORE_ID
                    || record["blocker"]["provider"] != "store"
                    || hash.len() != 64
                    || !hash.bytes().all(|c| c.is_ascii_hexdigit())
                    || target["browserVersion"] != CHROME_VERSION
                {
                    return Err(Fault("RELEASE_INVALID"));
                }
                Ok(ArrayString::from(hash).expect("validated 64-digit checksum"))
            }
            _ => Err(Fault("RELEASE_INVALID")),
        }
    };
    let checked_source = if matches!(command, "ensure" | "prepare" | "activate") {
        Some(identity()?)
    } else {
        None
    };
    // Steady-state setup needs no browser driver, subprocess or Tokio runtime.
    // Recheck the selection under the same ownership lock used by activation.
    if command == "ensure" && name.is_none() && root.join("config.toml").is_file() {
        let _owner = ProfileLock::acquire(&root)?;
        if !root.join(install::MARKER).try_exists()? && root.join("config.toml").is_file() {
            let selected = Config::load(&root)?.release;
            if install::ready(
                &root,
                &selected,
                checked_source.as_deref().expect("ensure identity"),
            )? {
                if !root.join("state/blocker.json").is_file() {
                    return Err(Fault("BLOCKER_SETUP_REQUIRED"));
                }
                println!("{}", ready_output(&root, &selected, false));
                return Ok(());
            }
        }
    }
    // Identify the driver before entering Tokio. exec on Unix avoids an extra
    // long-lived process. Windows inherits all three pipes into the child.
    if matches!(command, "run" | "ensure" | "activate") {
        let driver_release = match (command, &name) {
            ("run", _) => Config::load(&root)?.release,
            ("activate", Some(v)) => v.clone(),
            ("ensure", Some(v)) => v.clone(),
            ("ensure", None) => format!("native-{VERSION}-{}", identifier()?),
            _ => return Err(Fault("INVALID_REQUEST")),
        };
        let driver = root.join("releases").join(&driver_release).join("driver");
        let clean = [
            "PLAYWRIGHT_NODE_EXE",
            "PLAYWRIGHT_CLI_JS",
            "NODE_OPTIONS",
            "NODE_PATH",
            "PWDEBUG",
            "CI",
            "GITHUB_ACTIONS",
        ];
        // Capture what Chrome currently displays, including fallback fonts. The
        // pinned driver otherwise waits for document.fonts.ready before each PNG.
        const SKIP_FONT_WAIT: &str = "PW_TEST_SCREENSHOT_NO_FONTS_READY";
        if env::var_os("PLAYWRIGHT_DRIVER_PATH").as_deref() != Some(driver.as_os_str())
            || env::var_os(SKIP_FONT_WAIT).as_deref() != Some("1".as_ref())
            || clean.iter().any(|k| env::var_os(k).is_some())
        {
            let mut child = Command::new(env::current_exe()?);
            child
                .args(env::args_os().skip(1))
                .env("PLAYWRIGHT_DRIVER_PATH", driver)
                .env(SKIP_FONT_WAIT, "1");
            for key in clean {
                child.env_remove(key);
            }
            if command == "ensure" && name.is_none() {
                child.args(["--release", &driver_release]);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(child.exec().into());
            }
            #[cfg(windows)]
            {
                let status = child.status()?;
                std::process::exit(status.code().unwrap_or(2));
            }
        }
        name = Some(driver_release);
    }
    if command == "status" {
        let config = Config::load(&root)?;
        let manifest: Value = serde_json::from_slice(&read_small(
            &root
                .join("releases")
                .join(&config.release)
                .join("manifest.json"),
            16 * 1024 * 1024,
        )?)?;
        let blocker: Value =
            serde_json::from_slice(&read_small(&root.join("state/blocker.json"), 8192)?)?;
        println!(
            "{}",
            json!({"code":"OK","appVersion":manifest["appVersion"],"browserVersion":manifest["browserVersion"],"release":config.release,"blockerProvider":blocker["provider"],"blockerVersion":blocker["version"],"maintenancePending":root.join(install::MARKER).is_file()})
        );
        return Ok(());
    }
    let lock = ProfileLock::acquire(&root)?;
    if command == "recover" {
        if !confirmed {
            return Err(Fault("RECOVERY_CONFIRMATION_REQUIRED"));
        }
        println!("{}", install::recover(&root, &lock, true)?);
        return Ok(());
    }
    if root.join(install::MARKER).try_exists()? {
        if command == "ensure" {
            install::recover(&root, &lock, false)?;
        } else {
            return Err(Fault("MAINTENANCE_REQUIRED"));
        }
    }
    let name = name.ok_or(Fault("INVALID_REQUEST"))?;
    if command == "run" {
        let mut config = Config::load(&root)?;
        if config.release != name || !install::ready(&root, &name, "")? {
            return Err(Fault("RELEASE_INVALID"));
        }
        config.headless = !headed;
        if let Some(mode) = mode {
            config.tab_policy = mode.into();
        }
        return browser_runtime()?.block_on(crate::transport::run(
            &root,
            config,
            parent_pipe,
            &lock,
        ));
    }
    let source = checked_source.expect("setup command has an identity");
    if command == "ensure" && root.join("config.toml").try_exists()? {
        let selected = Config::load(&root)?.release;
        if install::ready(&root, &selected, &source)? {
            if !root.join("state/blocker.json").is_file() {
                return Err(Fault("BLOCKER_SETUP_REQUIRED"));
            }
            println!("{}", ready_output(&root, &selected, false));
            return Ok(());
        }
    }
    if command != "activate" {
        install::prepare(&root, &name, &source, &lock)?;
    }
    if command != "prepare"
        && let Err(fault) = browser_runtime()
            .and_then(|runtime| runtime.block_on(install::activate(&root, &name, &source, &lock)))
    {
        // Only discard the candidate this ensure command just prepared,
        // and only after the prior state has been safely restored.
        if command == "ensure"
            && !root.join(install::MARKER).exists()
            && (!root.join("config.toml").try_exists()?
                || Config::load(&root).is_ok_and(|cfg| cfg.release != name))
        {
            fs::remove_dir_all(root.join("releases").join(name))?;
        }
        return Err(fault);
    }
    println!("{}", ready_output(&root, &name, true));
    Ok(())
}
fn ready_output(root: &Path, release: &str, changed: bool) -> Value {
    json!({"code":"OK","appVersion":VERSION,"release":release,"changed":changed,"executable":root.join("releases").join(release).join(PROGRAM)})
}
pub fn cli() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}: {}", e.0, e.message());
            ExitCode::from(2)
        }
    }
}
