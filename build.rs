use std::path::{Path, PathBuf};

fn main() -> std::io::Result<()> {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    rune_i18n::codegen::generate(Path::new("i18n"), &out)
}
