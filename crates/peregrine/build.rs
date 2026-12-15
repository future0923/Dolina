fn main() {
    // Optional test-only source module. Never link a plugin into production via the environment.
    println!("cargo:rustc-check-cfg=cfg(native_fixture)");
    println!("cargo:rerun-if-env-changed=PEREGRINE_NATIVE_TEST_SOURCE");
    if std::env::var_os("CARGO_FEATURE_UI_TEST").is_some()
        && let Some(source) = std::env::var_os("PEREGRINE_NATIVE_TEST_SOURCE")
    {
        let source = std::path::PathBuf::from(source).canonicalize().expect("native UI test source");
        println!("cargo:rerun-if-changed={}", source.display());
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::write(out.join("native_fixture.rs"), format!("#[path = {source:?}] mod fixture_plugin;")).unwrap();
        println!("cargo:rustc-cfg=native_fixture");
    }
    println!("cargo:rerun-if-changed=src/attachment_media.m");
    println!("cargo:rerun-if-changed=src/voice_native.m");
    println!("cargo:rerun-if-changed=src/notifications_native.m");
    println!("cargo:rerun-if-changed=src/computer_access.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let target = std::env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo target architecture");
    let arch = if target == "aarch64" {
        "arm64"
    } else {
        "x86_64"
    };
    let archive = out.join("libperegrine_native.a");
    let objects = ["attachment_media", "voice_native", "computer_access", "notifications_native"].map(|name| {
        let object = out.join(format!("{name}.o"));
        assert!(
            std::process::Command::new("xcrun")
                .args(["clang", "-arch", arch, "-fobjc-arc", "-c"])
                .arg(format!("src/{name}.m"))
                .arg("-o")
                .arg(&object)
                .status()
                .expect("Xcode command-line tools")
                .success()
        );
        object
    });
    assert!(
        std::process::Command::new("xcrun")
            .args(["ar", "crs"])
            .arg(&archive)
            .args(&objects)
            .status()
            .expect("Xcode archiver")
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=peregrine_native");
    for framework in [
        "AppKit",
        "UserNotifications",
        "ApplicationServices",
        "ImageIO",
        "AVFoundation",
        "CoreVideo",
        "CoreMedia",
        "QuartzCore",
        "Speech",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
