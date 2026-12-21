//! Builds the UEFI boot menu (`crates/boot`) and exposes it to the installer
//! as `$OUT_DIR/rustyboot.efi`, so the installer is a single self-contained binary.
//!
//! Set `RUSTYBOOT_EFI=/path/to/rustyboot.efi` to skip the nested build.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let dest = out.join("rustyboot.efi");
    println!("cargo:rerun-if-env-changed=RUSTYBOOT_EFI");

    // Writing raw drives needs administrator rights: have Windows ask when the program starts.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
    }

    if let Ok(p) = std::env::var("RUSTYBOOT_EFI") {
        std::fs::copy(&p, &dest).unwrap_or_else(|e| panic!("cannot copy RUSTYBOOT_EFI={p}: {e}"));
        return;
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let boot = manifest.join("../boot");
    for p in ["../boot/src", "../boot/Cargo.toml", "../core/src", "../../assets/fonts", "../../assets/rbloop"] {
        println!("cargo:rerun-if-changed={p}");
    }

    let build = |mut cmd: Command| -> bool {
        cmd.args(["build", "--release", "--manifest-path"]).arg(boot.join("Cargo.toml")).current_dir(&boot);
        // Don't leak the host build's settings into the UEFI build.
        for v in ["CARGO_ENCODED_RUSTFLAGS", "RUSTFLAGS", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "RUSTC_WORKSPACE_WRAPPER", "CARGO_MAKEFLAGS", "MAKEFLAGS"] {
            cmd.env_remove(v);
        }
        cmd.status().map(|s| s.success()).unwrap_or(false)
    };
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut ok = build(Command::new(cargo));
    if !ok {
        // Distro-packaged rustc has no UEFI target; fall back to the rustup toolchain if there is one.
        let which = |tool: &str| {
            Command::new("rustup").args(["which", tool]).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        if let (Some(cargo), Some(rustc)) = (which("cargo"), which("rustc")) {
            let mut cmd = Command::new(cargo);
            cmd.env("RUSTC", rustc).env_remove("RUSTDOC");
            ok = build(cmd);
        }
    }
    if !ok {
        panic!(
            "\n\nBuilding the UEFI boot menu failed.\nInstall the UEFI target with rustup:\n    rustup target add x86_64-unknown-uefi\n"
        );
    }
    let built = boot.join("target/x86_64-unknown-uefi/release/rustyboot.efi");
    std::fs::copy(&built, &dest).unwrap_or_else(|e| panic!("cannot copy {}: {e}", built.display()));
}
