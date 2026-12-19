use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn sources(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            sources(&path, files)?;
        } else if path.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

/// Give every daemon source/dependency change a stable identity across targets.
/// The desktop and cross-compiled payloads therefore agree on the expected build,
/// while a same-version daemon can still be upgraded after its code changes.
fn main() -> io::Result<()> {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest.parent().unwrap();
    let mut files = vec![manifest.join("Cargo.toml"), manifest.join("build.rs")];
    sources(&manifest.join("src"), &mut files)?;
    sources(&workspace.join("vt/src"), &mut files)?;
    files.push(workspace.join("vt/Cargo.toml"));
    sources(&workspace.join("net/src"), &mut files)?;
    files.push(workspace.join("net/Cargo.toml"));
    let lock = workspace.join("Cargo.lock");
    if lock.is_file() {
        files.push(lock);
    }
    files.sort();

    let mut hash = Sha256::new();
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path.strip_prefix(workspace).unwrap_or(&path);
        hash.update(relative.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(fs::read(&path)?);
        hash.update([0]);
    }
    println!(
        "cargo:rustc-env=RETTY_BUILD_FINGERPRINT={:x}",
        hash.finalize()
    );

    // Also compute the deterministic cross-platform source fingerprint for `retty-net-helper`
    // so `retty-daemon` verifies the exact running helper build (not just semver).
    let helper_dir = workspace.join("net-helper");
    let mut helper_files = vec![helper_dir.join("Cargo.toml"), helper_dir.join("build.rs")];
    sources(&helper_dir.join("src"), &mut helper_files)?;
    sources(&helper_dir.join("bpf"), &mut helper_files)?;
    let mut helper_entries: Vec<(String, PathBuf)> = helper_files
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
    helper_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut helper_hash = Sha256::new();
    for (rel, path) in helper_entries {
        println!("cargo:rerun-if-changed={}", path.display());
        helper_hash.update(rel.as_bytes());
        helper_hash.update([0]);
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
        helper_hash.update(&normalized);
        helper_hash.update([0]);
    }
    println!(
        "cargo:rustc-env=RETTY_HELPER_BUILD_FINGERPRINT={:x}",
        helper_hash.finalize()
    );
    Ok(())
}
