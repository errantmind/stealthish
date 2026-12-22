//! Installation inputs are pinned in the executable. Never run browser installers.
use crate::{
    data::*,
    release::{DRIVER_NAME, DRIVER_VERSION, NODE_VERSION, sha256_hex},
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const DOWNLOAD_MAX: u64 = 600 * 1024 * 1024;
const TAR_MAX: u64 = 1500 * 1024 * 1024;
const DRIVER_SHA: &str = "38ddd222a75764f8f876487ec8e4a41b7d390a55b2d5fa7518e5caad5274ee0b";

fn download(cache: &Path, name: &str, url: &str, expected: &str) -> Result<PathBuf> {
    let target = cache.join(name);
    if target.try_exists()? && digest(&target, DOWNLOAD_MAX)?.as_str() == expected {
        return Ok(target);
    }
    // Use the host trust store, including the enterprise laptop's trusted roots.
    // The content hash remains mandatory independently of certificate trust.
    let roots = rustls_native_certs::load_native_certs();
    if roots.certs.is_empty() || roots.certs.len() > 16_384 {
        return Err(Fault("TLS_TRUST_UNAVAILABLE"));
    }
    let certs = roots
        .certs
        .iter()
        .map(|v| ureq::tls::Certificate::from_der(v.as_ref()).to_owned());
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(certs.into())
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(4)
        .timeout_global(Some(Duration::from_secs(600)))
        .timeout_connect(Some(Duration::from_secs(30)))
        .build();
    let response = ureq::Agent::new_with_config(config)
        .get(url)
        .call()
        .map_err(|_| Fault("DOWNLOAD_FAILED"))?;
    if response.status().as_u16() != 200 {
        return Err(Fault("DOWNLOAD_FAILED"));
    }
    let mut input = response
        .into_body()
        .into_with_config()
        .limit(DOWNLOAD_MAX)
        .reader();
    let mut temp = tempfile::NamedTempFile::new_in(cache)?;
    let mut sha = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024].into_boxed_slice();
    let mut total = 0u64;
    // A Read implementation may return short blocks. The byte count bounds the loop.
    while total <= DOWNLOAD_MAX {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > DOWNLOAD_MAX {
            return Err(Fault("DOWNLOAD_FAILED"));
        }
        temp.write_all(&buffer[..n])?;
        sha.update(&buffer[..n]);
    }
    if sha256_hex(&sha.finalize()).as_str() != expected {
        return Err(Fault("CHECKSUM_FAILED"));
    }
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|_| Fault("FILE_ERROR"))?;
    Ok(target)
}

/// Extract regular files under one archive prefix. Output paths never come from a shell.
fn extract<R: Read>(archive: R, prefix: &Path, root: &Path, single: Option<&str>) -> Result<()> {
    private_dir(root)?;
    let mut total = 0u64;
    let mut copied = 0u32;
    for (index, entry) in tar::Archive::new(archive).entries()?.enumerate() {
        if index >= 16000 {
            return Err(Fault("ARCHIVE_LIMIT"));
        }
        let mut entry = entry?;
        let path = entry.path()?;
        if !path.starts_with(prefix) {
            continue;
        }
        let rel = path.strip_prefix(prefix).expect("matched prefix");
        let destination = if let Some(name) = single {
            if !rel.as_os_str().is_empty() {
                continue;
            }
            root.join(name)
        } else {
            if rel.as_os_str().is_empty() {
                continue;
            }
            for part in rel.components() {
                let Component::Normal(name) = part else {
                    return Err(Fault("ARCHIVE_INVALID"));
                };
                let s = name.to_str().ok_or(Fault("ARCHIVE_INVALID"))?;
                if s.contains([':', '\\']) || s.ends_with(['.', ' ']) {
                    return Err(Fault("ARCHIVE_INVALID"));
                }
            }
            root.join(rel)
        };
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            fs::create_dir_all(&destination)?;
            continue;
        }
        if !kind.is_file() {
            return Err(Fault("ARCHIVE_INVALID"));
        }
        let size = entry.size();
        total = total.checked_add(size).ok_or(Fault("ARCHIVE_LIMIT"))?;
        if total > TAR_MAX {
            return Err(Fault("ARCHIVE_LIMIT"));
        }
        fs::create_dir_all(destination.parent().ok_or(Fault("ARCHIVE_INVALID"))?)?;
        let mut file = File::create_new(&destination)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(
                if entry.header().mode()? & 0o111 != 0 {
                    0o700
                } else {
                    0o600
                },
            ))?;
        }
        if std::io::copy(&mut entry, &mut file)? != size {
            return Err(Fault("ARCHIVE_INVALID"));
        }
        copied += 1;
    }
    if copied == 0 || (single.is_some() && copied != 1) {
        return Err(Fault("ARCHIVE_INVALID"));
    }
    Ok(())
}

pub fn components(cache: &Path, release: &Path) -> Result<()> {
    private_dir(cache)?;
    let driver = release.join("driver");
    private_dir(&driver)?;
    let filename = format!("{DRIVER_NAME}-{DRIVER_VERSION}.tgz");
    let core = download(
        cache,
        &filename,
        &format!("https://registry.npmjs.org/{DRIVER_NAME}/-/{filename}"),
        DRIVER_SHA,
    )?;
    extract(
        GzDecoder::new(File::open(core)?),
        Path::new("package"),
        &driver.join("package"),
        None,
    )?;
    crate::identity::prepare(&driver)?;
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        const NODE_SHA: &str = "6e1db87ef58b8819e5d5402eff1536491b18edd8eb7bee5ef7897876e88dc5ff";
        #[cfg(target_os = "macos")]
        const NODE_SHA: &str = "bed7eea5325e1108f32ce5228ddd6a5f0f08a499ee42aa7442aea583702f6057";
        let node_name = format!("node-v{NODE_VERSION}-{TARGET}");
        let node = download(
            cache,
            &format!("{node_name}.tar.gz"),
            &format!("https://nodejs.org/dist/v{NODE_VERSION}/{node_name}.tar.gz"),
            NODE_SHA,
        )?;
        extract(
            GzDecoder::new(File::open(node)?),
            &Path::new(&node_name).join("bin/node"),
            &driver,
            Some("node"),
        )?;
    }
    #[cfg(target_os = "linux")]
    {
        use std::io::{Seek, SeekFrom};
        let filename = format!("google-chrome-stable_{CHROME_VERSION}-1_amd64.deb");
        let deb = download(
            cache,
            &filename,
            &format!(
                "https://dl.google.com/linux/chrome/deb/pool/main/g/google-chrome-stable/{filename}"
            ),
            "fad824640cf22c30d0107952e4fa725da307e249e3401ffce67106e9229d6c78",
        )?;
        let mut source = File::open(deb)?;
        let mut magic = [0u8; 8];
        source.read_exact(&mut magic)?;
        if &magic != b"!<arch>\n" {
            return Err(Fault("ARCHIVE_INVALID"));
        }
        for _ in 0..32 {
            let mut header = [0u8; 60];
            source.read_exact(&mut header)?;
            if &header[58..] != b"`\n" {
                return Err(Fault("ARCHIVE_INVALID"));
            }
            let name = str::from_utf8(&header[..16])
                .map_err(|_| Fault("ARCHIVE_INVALID"))?
                .trim()
                .trim_end_matches('/');
            let size = str::from_utf8(&header[48..58])
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|&n| n <= DOWNLOAD_MAX)
                .ok_or(Fault("ARCHIVE_INVALID"))?;
            if name == "data.tar.xz" {
                extract(
                    lzma_rust2::XzReader::new(source.take(size), false),
                    Path::new("./opt/google/chrome"),
                    &release.join("browser"),
                    None,
                )?;
                break;
            }
            source.seek(SeekFrom::Current((size + (size % 2)) as i64))?;
        }
        crate::blocker::register(&release.join("browser/extensions"))?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        use std::process::{Command, Stdio};
        let image = crate::release::macos_image()?;
        let dmg = download(
            cache,
            &format!("chrome-{}.dmg", image.sha256),
            image.url,
            image.sha256,
        )?;
        if fs::metadata(&dmg)?.len() != image.size {
            return Err(Fault("ARCHIVE_INVALID"));
        }
        // Native stderr stays in the CLI log. Pi can relay the matching detail line
        // without exposing the command arguments, paths or other child output.
        let execute = |cmd: &mut Command, seconds, stage: Fault| {
            let started = cmd.stdin(Stdio::null()).spawn();
            let tool = cmd
                .get_program()
                .to_str()
                .and_then(|s| s.strip_prefix("/usr/bin/"))
                .expect("fixed macOS system utility");
            let mut child = started.map_err(|error| {
                eprintln!("{} detail: {tool} could not start: {error}.", stage.0);
                stage
            })?;
            match wait_for_exit(&mut child, seconds) {
                Ok(status) if status.success() => return Ok(child),
                Ok(status) => eprintln!("{} detail: {tool} {status}.", stage.0),
                Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                    eprintln!("{} detail: {tool} timed out after {seconds}s.", stage.0);
                }
                Err(error) => eprintln!("{} detail: {tool} wait failed: {error}.", stage.0),
            }
            Err(stage)
        };
        let run = |cmd: &mut Command, seconds, stage| {
            execute(cmd.stdout(Stdio::null()), seconds, stage).map(drop)
        };
        let directory = release.join("browser");
        private_dir(&directory)?;
        let bundle = directory.join("Google Chrome.app");
        // The mount must stay outside staging. Never run recursive cleanup on it,
        // even if macOS attached the image but the command timed out.
        let mount = tempfile::Builder::new()
            .prefix("chrome-mount-")
            .tempdir_in(cache)?
            .keep();
        let mounted = run(
            Command::new("/usr/bin/hdiutil")
                .args(["attach", "-readonly", "-nobrowse", "-mountpoint"])
                .arg(&mount)
                .arg(&dmg),
            120,
            Fault("MACOS_IMAGE_MOUNT"),
        );
        let attached = mounted.is_ok()
            || fs::metadata(&mount).is_ok_and(|info| {
                fs::metadata(cache).is_ok_and(|parent| info.dev() != parent.dev())
            });
        let copied = mounted.and_then(|()| {
            // Do not copy HFS Finder info or resource forks into the signed bundle.
            // Strict verification rejects them. Keep quarantine and ACLs explicitly.
            run(
                Command::new("/usr/bin/ditto")
                    .args(["--norsrc", "--qtn", "--acl"])
                    .arg(mount.join("Google Chrome.app"))
                    .arg(&bundle),
                180,
                Fault("MACOS_BUNDLE_COPY"),
            )
        });
        if attached {
            run(
                Command::new("/usr/bin/hdiutil").arg("detach").arg(&mount),
                60,
                Fault("MACOS_IMAGE_DETACH"),
            )?;
        }
        match fs::remove_dir(&mount) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        copied?;
        // Validate the entire bundle. Only the outer app has Chrome's identifier.
        run(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--deep", "--all-architectures"])
                .arg(&bundle),
            120,
            Fault("MACOS_BUNDLE_SIGNATURE"),
        )?;
        run(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--all-architectures", "-R"])
                .arg(r#"=anchor apple generic and identifier "com.google.Chrome" and certificate leaf[subject.OU] = "EQHXZ8M8AV""#)
                .arg(&bundle),
            60,
            Fault("MACOS_BUNDLE_IDENTITY"),
        )?;
        // Checking all present architectures does not require an ARM64 slice.
        run(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--architecture", "arm64"])
                .arg(&bundle),
            30,
            Fault("MACOS_BUNDLE_ARCH"),
        )?;
        // Read the exact release version from the verified app's signed Info.plist.
        let invalid_version = Fault("MACOS_BUNDLE_VERSION");
        let plist = execute(
            Command::new("/usr/bin/plutil")
                .args([
                    "-extract",
                    "CFBundleShortVersionString",
                    "raw",
                    "-expect",
                    "string",
                    "-n",
                ])
                .arg(bundle.join("Contents/Info.plist"))
                .stdout(Stdio::piped()),
            10,
            invalid_version,
        )?;
        let mut output = plist.stdout.expect("piped plutil output").take(64);
        let mut version = arrayvec::ArrayVec::<u8, 64>::new();
        std::io::copy(&mut output, &mut version).map_err(|error| {
            eprintln!("{} detail: plutil read failed: {error}.", invalid_version.0);
            invalid_version
        })?;
        if version.as_slice() != CHROME_VERSION.as_bytes() {
            let observed = match str::from_utf8(&version) {
                Ok("") => "empty version",
                Ok(s) if s.len() < 64 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') => s,
                _ => "invalid version",
            };
            eprintln!(
                "{} detail: plutil expected {CHROME_VERSION}, found {observed}.",
                invalid_version.0
            );
            return Err(invalid_version);
        }
    }
    #[cfg(windows)]
    windows_components(cache, release)?;
    if !release.join(CHROME).is_file()
        || !release.join(NODE).is_file()
        || !driver.join("package/cli.js").is_file()
    {
        return Err(Fault("ARCHIVE_INVALID"));
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn wait_for_exit(
    child: &mut std::process::Child,
    seconds: u64,
) -> std::io::Result<std::process::ExitStatus> {
    assert!((1..=180).contains(&seconds));
    let started = std::time::Instant::now();
    let failure = loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if started.elapsed() < Duration::from_secs(seconds) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Ok(None) => break std::io::ErrorKind::TimedOut.into(),
            Err(error) => break error,
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(failure)
}

#[cfg(windows)]
fn wait(child: &mut std::process::Child, seconds: u64) -> Result<()> {
    match wait_for_exit(child, seconds) {
        Ok(status) if status.success() => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(Fault("TIMEOUT")),
        _ => Err(Fault("ACQUISITION_FAILED")),
    }
}

#[cfg(windows)]
fn windows_components(cache: &Path, release: &Path) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    use std::process::{Command, Stdio};
    let node = download(
        cache,
        &format!("node-v{NODE_VERSION}-win-x64.exe"),
        &format!("https://nodejs.org/dist/v{NODE_VERSION}/win-x64/node.exe"),
        "ba4e6d110e8c1592a1ecd390f6b05f3da124b13871a5be62b341a07a853c6c32",
    )?;
    fs::copy(node, release.join(NODE))?;
    #[derive(serde::Deserialize)]
    struct Payload {
        offset: u64,
        size: u64,
        sha256: String,
    }
    #[derive(serde::Deserialize)]
    struct Installer {
        version: String,
        url: String,
        sha256: String,
        size: u64,
        payload: Payload,
    }
    let spec: Installer = serde_json::from_str(crate::release::WINDOWS_RETAIL)?;
    if spec.version != CHROME_VERSION {
        return Err(Fault("RELEASE_INVALID"));
    }
    let installer = download(
        cache,
        &format!("chrome-{}.exe", spec.sha256),
        &spec.url,
        &spec.sha256,
    )?;
    let system =
        PathBuf::from(std::env::var_os("SystemRoot").ok_or(Fault("UNSUPPORTED_PLATFORM"))?)
            .join("System32");
    let signature = |path: &Path, version: &str| -> Result<()> {
        let mut cmd = Command::new(system.join("WindowsPowerShell/v1.0/powershell.exe"));
        cmd.args(["-NoProfile","-NonInteractive","-Command", "$ErrorActionPreference='Stop';$s=Get-AuthenticodeSignature -LiteralPath $env:ST_CHECK_FILE;if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch '(?:^|,\\s*)O=Google LLC(?:,|$)') {exit 1};if ($env:ST_CHROME_VERSION){$v=(Get-Item -LiteralPath $env:ST_CHECK_FILE).VersionInfo;if($v.ProductName -ne 'Google Chrome' -or $v.ProductVersion -ne $env:ST_CHROME_VERSION){exit 1}}"]);
        cmd.env_remove("PSModulePath")
            .env("ST_CHECK_FILE", path)
            .env("ST_CHROME_VERSION", version);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        wait(&mut child, 45)
    };
    signature(&installer, "")?;
    let mut source = File::open(installer)?;
    if source.metadata()?.len() != spec.size
        || spec
            .payload
            .offset
            .checked_add(spec.payload.size)
            .is_none_or(|n| n > spec.size)
    {
        return Err(Fault("ARCHIVE_INVALID"));
    }
    let temp = tempfile::tempdir_in(release)?;
    let packed = temp.path().join("chrome.7z");
    source.seek(SeekFrom::Start(spec.payload.offset))?;
    if std::io::copy(
        &mut source.take(spec.payload.size),
        &mut File::create_new(&packed)?,
    )? != spec.payload.size
        || digest(&packed, DOWNLOAD_MAX)?.as_str() != spec.payload.sha256
    {
        return Err(Fault("CHECKSUM_FAILED"));
    }
    // Let inbox tar decode the signed payload. Extract its stream ourselves;
    // do not write and reread another full Chrome archive during installation.
    let mut child = Command::new(system.join("tar.exe"))
        .args(["-cf", "-", "--format", "pax", "@chrome.7z"])
        .current_dir(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().expect("archiver stdout is piped");
    let directory = release.join("browser/Chrome-bin");
    std::thread::scope(|scope| -> Result<()> {
        let unpack = scope.spawn(move || -> Result<()> {
            let mut stream = output.take(TAR_MAX + 32 * 1024 * 1024);
            extract(&mut stream, Path::new("Chrome-bin"), &directory, None)?;
            // tar can append padding after its end marker. Drain it before wait.
            let pad = std::io::copy(&mut stream.by_ref().take(65537), &mut std::io::sink())?;
            if pad > 65536 || stream.limit() == 0 {
                return Err(Fault("ARCHIVE_LIMIT"));
            }
            Ok(())
        });
        let status = wait(&mut child, 180);
        let result = unpack.join().expect("archive reader panicked");
        status.and(result)
    })?;
    signature(&release.join(CHROME), CHROME_VERSION)?;
    signature(
        &release
            .join("browser/Chrome-bin")
            .join(CHROME_VERSION)
            .join("chrome.dll"),
        CHROME_VERSION,
    )?;
    let preferences = serde_json::json!({"initial_extensions":{"provider_name":"Stealthish","list":[STORE_ID]},"distribution":{"skip_first_run_ui":true,"import_bookmarks":false,"import_history":false,"import_search_engine":false,"do_not_create_desktop_shortcut":true,"do_not_create_quick_launch_shortcut":true,"do_not_create_taskbar_shortcut":true,"suppress_first_run_default_browser_prompt":true}});
    serde_json::to_writer(
        File::create_new(release.join("browser/Chrome-bin/initial_preferences"))?,
        &preferences,
    )?;
    Ok(())
}
