use sha2::{Digest, Sha256};
use std::fs;
use std::io;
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

/// Computes a deterministic cross-platform source fingerprint for `retty-net-helper`
/// so desktop, daemon, and cross-compiled Linux helper payloads agree on the exact build
/// even when the semver stays the same.
fn main() -> io::Result<()> {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut files = vec![manifest.join("Cargo.toml"), manifest.join("build.rs")];
    collect_files(&manifest.join("src"), &mut files)?;
    collect_files(&manifest.join("bpf"), &mut files)?;
    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|path| {
            let rel = path
                .strip_prefix(&manifest)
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
        // Normalize CRLF -> LF so Windows and Linux compute identical source fingerprints.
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
