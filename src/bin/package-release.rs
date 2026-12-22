//! Assemble already-built target executables. Never create tags or publish assets.
use goblin::elf::{Elf, header, symver::VER_FLG_WEAK};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};
use stealthish::release::{
    DARWIN_MINIMUM_MAJOR, DRIVER_NAME, DRIVER_VERSION, LINUX_CHROME, LINUX_MINIMUM_GLIBC,
    LINUX_TARGET, MACOS_CHROME, MACOS_MINIMUM_MAJOR, MACOS_TARGET, NODE_VERSION, STORE_ID,
    WINDOWS_CHROME, WINDOWS_RETAIL, WINDOWS_TARGET, sha256_hex,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<_> = std::env::args_os().skip(1).take(5).collect();
    if !matches!(args.len(), 3 | 4) {
        return Err("usage: package-release <GNU/Linux x86-64 executable> <Windows x64 executable> [Apple Silicon executable] <output directory>".into());
    }
    let version = env!("CARGO_PKG_VERSION");
    let root = PathBuf::from(args.pop().expect("validated output argument"));
    fs::create_dir_all(&root)?;
    let dest = root.join(format!("v{version}"));
    if dest.try_exists()? {
        return Err("release asset directory already exists".into());
    }
    let stage = tempfile::tempdir_in(&root)?;
    let windows: Value = serde_json::from_str(WINDOWS_RETAIL)?;
    if windows["version"] != WINDOWS_CHROME || windows["executable"] != "Chrome-bin/chrome.exe" {
        return Err("Windows retail artifact disagrees with the release pins".into());
    }
    if args.len() == 3 {
        stealthish::release::macos_image()?;
    }
    let mut manifest = json!({
        "schemaVersion":2, "protocolVersion":1, "appVersion":version,
        "driver":{"name":DRIVER_NAME, "version":DRIVER_VERSION, "node":NODE_VERSION},
        "blocker":{"provider":"store", "id":STORE_ID}, "targets":{}
    });
    let platforms = [
        (LINUX_TARGET, "", LINUX_CHROME),
        (WINDOWS_TARGET, ".exe", WINDOWS_CHROME),
        (MACOS_TARGET, "", MACOS_CHROME),
    ];
    assert!(args.len() <= platforms.len());
    for (path, (target, ext, chrome)) in args.into_iter().zip(platforms) {
        let path = PathBuf::from(path);
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || !(4096..=128 * 1024 * 1024).contains(&meta.len()) {
            return Err("invalid release executable".into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        fs::File::open(path)?
            .take(meta.len() + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != meta.len() {
            return Err("executable changed during packaging".into());
        }
        let id = format!("stealthish/{version}/{target}/protocol-1");
        if !bytes.windows(id.len()).any(|s| s == id.as_bytes()) {
            return Err("executable does not match the target and version".into());
        }
        if target == LINUX_TARGET {
            // Inspect the executable itself, without running it on the publisher's host.
            let elf = Elf::parse(&bytes)?;
            if !elf.is_64
                || !elf.little_endian
                || elf.header.e_machine != header::EM_X86_64
                || !matches!(elf.header.e_type, header::ET_DYN | header::ET_EXEC)
                || elf.interpreter != Some("/lib64/ld-linux-x86-64.so.2")
            {
                return Err(
                    "expected an x86-64 GNU/Linux executable with the system loader".into(),
                );
            }
            let dynamic = elf.dynamic.as_ref().ok_or("no ELF dynamic table")?;
            if !elf.rpaths.is_empty() || !elf.runpaths.is_empty() {
                return Err("Linux release must not embed a library search path".into());
            }
            // DT_RELRSZ, DT_RELR and DT_RELRENT need a newer loader than glibc 2.31.
            if dynamic
                .dyns
                .iter()
                .any(|entry| matches!(entry.d_tag, 35..=37))
            {
                return Err(
                    "packed relative relocations are not supported by the baseline loader".into(),
                );
            }
            const SYSTEM_LIBRARIES: &[&str] = &[
                "libc.so.6",
                "libm.so.6",
                "libgcc_s.so.1",
                "libpthread.so.0",
                "libdl.so.2",
                "librt.so.1",
                "libutil.so.1",
                "ld-linux-x86-64.so.2",
            ];
            if !elf.libraries.contains(&"libc.so.6") || elf.libraries.len() > SYSTEM_LIBRARIES.len()
            {
                return Err("unexpected Linux library set".into());
            }
            for library in &elf.libraries {
                if !SYSTEM_LIBRARIES.contains(library) {
                    return Err(format!("unexpected Linux shared dependency: {library}").into());
                }
            }
            let mut highest_glibc = ([0u16; 3], "");
            let [major, minor] = LINUX_MINIMUM_GLIBC;
            for need in elf.verneed.as_ref().ok_or("no ELF version needs table")? {
                let library = elf
                    .dynstrtab
                    .get_at(need.vn_file)
                    .ok_or("invalid ELF library name")?;
                if !elf.libraries.contains(&library) {
                    return Err("unknown ELF version provider".into());
                }
                let (prefix, limit) = if library == "libgcc_s.so.1" {
                    ("GCC_", [7, 0, 0]) // Highest GCC version node in the reference libgcc_s.
                } else {
                    ("GLIBC_", [major, minor, 0])
                };
                for requirement in &need {
                    let name = elf
                        .dynstrtab
                        .get_at(requirement.vna_name)
                        .ok_or("invalid ELF version name")?;
                    let mut parts = name
                        .strip_prefix(prefix)
                        .ok_or("unknown Linux ABI namespace")?
                        .split('.');
                    let version: [u16; 3] = [
                        parts.next().ok_or("missing ABI major")?.parse()?,
                        parts.next().ok_or("missing ABI minor")?.parse()?,
                        parts.next().unwrap_or("0").parse()?,
                    ];
                    if parts.next().is_some() {
                        return Err(format!("unknown Linux ABI: {name}").into());
                    }
                    if requirement.vna_flags & VER_FLG_WEAK != 0 {
                        continue;
                    }
                    if version > limit {
                        return Err(format!(
                            "{library} requires {name}, above the supported Linux ABI"
                        )
                        .into());
                    }
                    if prefix == "GLIBC_" && version > highest_glibc.0 {
                        highest_glibc = (version, name);
                    }
                }
            }
            let (_, symbol) = highest_glibc;
            if symbol.is_empty() {
                return Err("missing mandatory glibc imports".into());
            }
            println!("Linux ABI: highest mandatory {symbol}; supported minimum {major}.{minor}");
        } else if target == WINDOWS_TARGET {
            let offset = u32::from_le_bytes(bytes[60..64].try_into()?) as usize;
            if !bytes.starts_with(b"MZ")
                || bytes.get(offset..).and_then(|v| v.get(..6))
                    != Some(b"PE\0\0\x64\x86".as_slice())
            {
                return Err("invalid Windows target".into());
            }
            if bytes.get(offset + 8..offset + 12) != Some(&[0; 4]) {
                return Err(
                    "Windows COFF timestamp must be zero; build with the repository's MinGW flags"
                        .into(),
                );
            }
        } else {
            use goblin::mach::{
                MachO,
                constants::cputype::CPU_TYPE_ARM64,
                header::MH_EXECUTE,
                load_command::{CommandVariant, PLATFORM_MACOS},
            };
            assert_eq!(target, MACOS_TARGET);
            let image = MachO::parse(&bytes, 0)?;
            if !image.is_64
                || !image.little_endian
                || image.header.cputype != CPU_TYPE_ARM64
                || image.header.filetype != MH_EXECUTE
            {
                return Err("expected a thin ARM64 macOS executable".into());
            }
            let mut deployment = None;
            let mut signature = false;
            for command in &image.load_commands {
                match &command.command {
                    CommandVariant::BuildVersion(build) => {
                        if build.platform != PLATFORM_MACOS
                            || deployment.replace(build.minos).is_some()
                        {
                            return Err("invalid macOS deployment command".into());
                        }
                    }
                    CommandVariant::CodeSignature(blob) => {
                        // Structural check only. Verify the signature on the Mac before packaging.
                        signature = bytes
                            .get(blob.dataoff as usize..)
                            .and_then(|data| data.get(..blob.datasize as usize))
                            .is_some_and(|data| {
                                data.len() >= 12 && data.starts_with(&0xfade0cc0u32.to_be_bytes())
                            });
                    }
                    _ => (),
                }
            }
            if deployment != Some(MACOS_MINIMUM_MAJOR << 16) || !signature {
                return Err(
                    "expected a signed ARM64 binary built for the declared macOS minimum".into(),
                );
            }
        }
        let filename = format!("stealthish-{version}-{target}{ext}");
        let sha = sha256_hex(&Sha256::digest(&bytes));
        let out = stage.path().join(&filename);
        let mut f = fs::File::create_new(&out)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(out, fs::Permissions::from_mode(0o755))?;
        }
        let mut item =
            json!({"app":{"filename":filename,"sha256":sha.as_str()},"browserVersion":chrome});
        match target {
            LINUX_TARGET => {
                let [major, minor] = LINUX_MINIMUM_GLIBC;
                item["minimumGlibc"] = Value::from(format!("{major}.{minor}"));
            }
            WINDOWS_TARGET => item["minimumWindowsBuild"] = Value::from(22000),
            MACOS_TARGET => item["minimumDarwinMajor"] = Value::from(DARWIN_MINIMUM_MAJOR),
            _ => unreachable!("unknown release target"),
        }
        manifest["targets"][target] = item;
    }
    let mut file = fs::File::create_new(stage.path().join("stealthish-release.json"))?;
    serde_json::to_writer_pretty(&mut file, &manifest)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(stage.path(), &dest)?;
    println!("{}", dest.display());
    Ok(())
}
