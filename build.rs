fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/wispr.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/wispr.ico");
        res.set("ProductName", "FlowRust");
        res.set(
            "FileDescription",
            "FlowRust — unofficial lightweight Rust dictation overlay & CLI (requires an active account)",
        );
        if let Err(err) = res.compile() {
            panic!("Failed to compile Windows icon resource: {err}");
        }
    }
}
