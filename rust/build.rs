//! Expose the full Rust target triple so the runtime directory
//! (`~/.z2o/runtime/<version>/<target>/`) matches the bootstrap scripts for
//! every cross-compiled release, not just the host.
fn main() {
    let target = match std::env::var("TARGET") {
        Ok(t) if !t.trim().is_empty() => t,
        Ok(_) => host_target().to_owned(),
        Err(e) => panic!("cargo did not expose TARGET to build.rs: {e}"),
    };
    println!("cargo:rustc-env=Z2O_BUILD_TARGET={target}");
    println!("cargo:rerun-if-env-changed=TARGET");
    println!("cargo:rerun-if-changed=build.rs");
}

fn host_target() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "aarch64", not(windows), not(target_os = "macos"))) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}