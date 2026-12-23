fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=assets/trm-icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/trm-icon.ico");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon resource: {err}");
        }
    }
    // Windows gives the main thread 1 MB of stack, which GPUI overflows while laying out a large
    // element tree in a debug build. 8 MB is the usual default on Linux and macOS.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:{}", 8 * 1024 * 1024);
    }
}
