fn main() {
    println!("cargo:rerun-if-changed=src/attachment_media.m");
    println!("cargo:rerun-if-changed=src/voice_native.m");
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
    let objects = ["attachment_media", "voice_native", "computer_access"].map(|name| {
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
