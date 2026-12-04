fn main() {
    println!("cargo:rerun-if-changed=src/attachment_media.m");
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
    let object = out.join("attachment_media.o");
    let archive = out.join("libperegrine_attachment_media.a");
    assert!(
        std::process::Command::new("xcrun")
            .args([
                "clang",
                "-arch",
                arch,
                "-fobjc-arc",
                "-c",
                "src/attachment_media.m",
                "-o"
            ])
            .arg(&object)
            .status()
            .expect("Xcode command-line tools")
            .success()
    );
    assert!(
        std::process::Command::new("xcrun")
            .args(["ar", "crs"])
            .arg(&archive)
            .arg(&object)
            .status()
            .expect("Xcode archiver")
            .success()
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=peregrine_attachment_media");
    for framework in [
        "AppKit",
        "AVFoundation",
        "CoreVideo",
        "CoreMedia",
        "QuartzCore",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
