//! Embed the target's user program ELFs into Nano Core.
//!
//! `scripts/build.ps1` builds `kernel/user` for each target before the kernels
//! and places the executables (`nano-user`, `nano-helper` and `nano-cat`) in
//! `target/<triple>/<profile>/`.  This script copies those files into `OUT_DIR`
//! so `include_bytes!` can pick them up for the embedded initrd.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest_dir
        .parent()
        .and_then(|path| path.parent())
        .expect("kernel/core should live two levels below the workspace root")
        .to_path_buf();

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let triple = match arch.as_str() {
        "x86" => "i686-unknown-none",
        "x86_64" => "x86_64-unknown-none",
        other => panic!("unsupported target architecture for Nano user programs: {other}"),
    };
    let profile = env::var("PROFILE").unwrap_or_else(|_| "release".to_string());
    let target_dir = match env::var("CARGO_TARGET_DIR") {
        Ok(path) => PathBuf::from(path),
        Err(_) => workspace.join("target"),
    };
    let target_profile = target_dir.join(triple).join(&profile);

    println!("cargo:rerun-if-env-changed=PROFILE");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    for (binary, embedded) in [
        ("nano-user", "nano-user.elf"),
        ("nano-helper", "nano-helper.elf"),
        ("nano-cat", "nano-cat.elf"),
    ] {
        let source = target_profile.join(binary);
        println!("cargo:rerun-if-changed={}", source.display());
        match fs::read(&source) {
            Ok(bytes) => {
                let output = out_dir.join(embedded);
                fs::write(&output, bytes).expect("could not write embedded user ELF");
            }
            Err(error) => panic!(
                "missing user program ELF at {} ({error}). Build `{binary}` for {triple} in the {profile} profile first (scripts/build.ps1 does this before the kernels).",
                source.display()
            ),
        }
    }
}
