use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, files)?;
        } else if path.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn emit_helper_fingerprint(manifest_dir: &Path) -> io::Result<()> {
    let helper_dir = manifest_dir.join("net-helper");
    let mut files = vec![helper_dir.join("Cargo.toml"), helper_dir.join("build.rs")];
    collect_files(&helper_dir.join("src"), &mut files)?;
    collect_files(&helper_dir.join("bpf"), &mut files)?;
    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&helper_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            (rel, path)
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hash = Sha256::new();
    for (rel, path) in entries {
        println!("cargo:rerun-if-changed={}", path.display());
        hash.update(rel.as_bytes());
        hash.update([0]);
        let raw = fs::read(&path)?;
        let mut normalized = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'\r' && raw.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            normalized.push(raw[i]);
            i += 1;
        }
        hash.update(&normalized);
        hash.update([0]);
    }
    println!(
        "cargo:rustc-env=RETTY_HELPER_BUILD_FINGERPRINT={:x}",
        hash.finalize()
    );
    Ok(())
}

fn write_payload_table(
    out_file: &Path,
    payload_dir: &Path,
    entries: &[(&str, &str)],
) -> io::Result<()> {
    let mut generated = File::create(out_file)?;
    for &(constant, name) in entries {
        let path = payload_dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_file() {
            let path = path.canonicalize()?;
            writeln!(
                generated,
                "pub static {constant}: &[u8] = include_bytes!({path:?});"
            )?;
        } else {
            writeln!(generated, "pub static {constant}: &[u8] = &[];")?;
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    rune_i18n::codegen::generate(Path::new("i18n"), &out)?;
    emit_helper_fingerprint(&manifest_dir)?;

    // Build server binaries before the desktop, then carry the Linux payloads
    // inside the desktop itself. A copied release executable must not lose the
    // ability to deploy merely because its former sibling directory is absent.
    println!("cargo:rerun-if-env-changed=RETTY_DAEMON_PAYLOAD_DIR");
    println!("cargo:rerun-if-env-changed=RETTY_HELPER_PAYLOAD_DIR");
    println!("cargo:rerun-if-env-changed=CARGO_TARGET_DIR");
    let target =
        PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));

    let daemon_payloads = std::env::var_os("RETTY_DAEMON_PAYLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| target.join("release/daemons"));
    write_payload_table(
        &out.join("daemon_payloads.rs"),
        &daemon_payloads,
        &[
            ("LINUX_X86_64", "retty-daemon-linux-x86_64"),
            ("LINUX_AARCH64", "retty-daemon-linux-aarch64"),
        ],
    )?;

    let helper_payloads = std::env::var_os("RETTY_HELPER_PAYLOAD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| target.join("release/helpers"));
    write_payload_table(
        &out.join("helper_payloads.rs"),
        &helper_payloads,
        &[
            ("LINUX_X86_64", "retty-net-helper-linux-x86_64"),
            ("LINUX_AARCH64", "retty-net-helper-linux-aarch64"),
        ],
    )?;
    Ok(())
}
