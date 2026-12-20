//! The library's stamp: the commit its engine is from and the compiler and
//! flags it was built with, which the suite prints and its row records
//! beside its own (`v0_stamp`).

use std::process::Command;

fn main() {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let version = Command::new(&rustc)
        .arg("--version")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if version.is_empty() {
        panic!("{rustc} --version said nothing");
    }
    let pin = std::fs::read_to_string("PIN").expect("the pin beside the manifest");
    let commit = std::fs::read_to_string("../v0-engine/COMMIT")
        .expect("../v0-engine/COMMIT: the sources are made by bench/scripts/v0.sh");
    if pin.trim() != commit.trim() {
        panic!(
            "v0-engine/ holds {} and PIN names {}: run bench/scripts/v0.sh",
            commit.trim(),
            pin.trim()
        );
    }
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS")
        .unwrap_or_default()
        .replace('\x1f', " ");
    println!(
        "cargo:rustc-env=SUPDB_V0_STAMP={} {}; {}",
        &pin.trim()[..7],
        version,
        flags.trim()
    );
    println!("cargo:rerun-if-changed=PIN");
    println!("cargo:rerun-if-changed=../v0-engine/COMMIT");
}
