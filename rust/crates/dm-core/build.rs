//! Exposes the four-part version in rust/VERSION as DM_VERSION (Cargo's own version cannot hold it).
use std::{env, fs, path::PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let version_file = manifest_dir.join("../../VERSION");
    println!("cargo:rerun-if-changed={}", version_file.display());
    let version = fs::read_to_string(&version_file).expect("rust/VERSION").trim().to_string();
    let parts: Vec<u16> = version.split('.').map(|part| part.parse().expect("numeric version part")).collect();
    assert_eq!(parts.len(), 4, "rust/VERSION must be x.y.z.w");
    println!("cargo:rustc-env=DM_VERSION={version}");
}
