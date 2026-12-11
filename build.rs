fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/wispr.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/wispr.ico");
        res.set("ProductName", "Wispr Flow CLI & Overlay");
        res.set(
            "FileDescription",
            "Wispr Flow floating micro-pill overlay, meeting notetaker & MCP server",
        );
        if let Err(err) = res.compile() {
            panic!("Failed to compile Windows icon resource: {err}");
        }
    }
}
