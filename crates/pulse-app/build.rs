fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if cfg!(not(target_os = "windows"))
        && target_os == "windows"
        && std::env::var("PULSE_CROSS_CHECK").is_ok()
    {
        // Allow host-side `cargo check --target x86_64-pc-windows-msvc` without
        // requiring `llvm-rc` on macOS; real Windows builds always run tauri_build::build().
        println!("cargo:rustc-cfg=desktop");
        println!("cargo:rustc-env=TAURI_ENV_TARGET_TRIPLE=x86_64-pc-windows-msvc");
        return;
    }
    tauri_build::build();
    if target_os == "macos" {
        build_shim();
    }
}

/// Compile the Objective-C shim (src/shim.m) into a static library.
/// It surfaces SMAppService status, the live NSDockTile view,
/// UNUserNotificationCenter delivery, NSProcessInfo thermal state,
/// and the Bonjour machine name — AppKit-era APIs with no C entry
/// point. Plain clang invocation; no extra build crates.
fn build_shim() {
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let obj = format!("{out_dir}/pulse_shim.o");
    let lib = format!("{out_dir}/libpulse_shim.a");
    println!("cargo:rerun-if-changed=src/shim.m");
    let status = std::process::Command::new("clang")
        .args([
            "-c",
            "-fobjc-arc",
            "-mmacosx-version-min=14.0",
            "src/shim.m",
            "-o",
            &obj,
        ])
        .status()
        .expect("failed to invoke clang for shim.m");
    assert!(status.success(), "clang failed compiling src/shim.m");
    let status = std::process::Command::new("ar")
        .args(["rcs", &lib, &obj])
        .status()
        .expect("failed to invoke ar for libpulse_shim.a");
    assert!(status.success(), "ar failed archiving libpulse_shim.a");
    println!("cargo:rustc-link-search=native={out_dir}");
    println!("cargo:rustc-link-lib=static=pulse_shim");
    for fw in ["ServiceManagement", "UserNotifications", "AppKit", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={fw}");
    }
}
