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
    DRIVER_NAME, DRIVER_VERSION, LINUX_CHROME, LINUX_MINIMUM_GLIBC, NODE_VERSION, STORE_ID,
    WINDOWS_CHROME, WINDOWS_RETAIL, sha256_hex,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: package-release <GNU/Linux x86-64 executable> <Windows x64 executable> <output directory>".into());
    }
    let version = env!("CARGO_PKG_VERSION");
    let root = PathBuf::from(&args[2]);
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
    let mut manifest = json!({
        "schemaVersion":2, "protocolVersion":1, "appVersion":version,
        "driver":{"name":DRIVER_NAME, "version":DRIVER_VERSION, "node":NODE_VERSION},
        "blocker":{"provider":"store", "id":STORE_ID}, "targets":{}
    });
    for (index, (target, ext, chrome)) in [
        ("linux-x64", "", LINUX_CHROME),
        ("win32-x64", ".exe", WINDOWS_CHROME),
    ]
    .into_iter()
    .enumerate()
    {
        let path = PathBuf::from(&args[index]);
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
        if index == 0 {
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
        } else {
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
        if index == 0 {
            let [major, minor] = LINUX_MINIMUM_GLIBC;
            item["minimumGlibc"] = Value::from(format!("{major}.{minor}"));
        } else {
            item["minimumWindowsBuild"] = Value::from(22000);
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
