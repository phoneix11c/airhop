fn main() {
    slint_build::compile("ui/main.slint").expect("failed to compile Slint UI");
    // Windows: put the Airhop icon into the .exe (Explorer, taskbar, Start menu).
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../packaging/windows/airhop.ico");
        res.set("ProductName", "Airhop");
        res.set("FileDescription", "Airhop hotspot");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
