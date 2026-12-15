fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-link-arg=-Wl,-install_name,@rpath/libdolina_desktop_sdk.dylib");
    }
}
