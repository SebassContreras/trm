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
}
