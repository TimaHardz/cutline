//! Embeds the app icon and version info into the Windows exe.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Cutline");
        res.set("FileDescription", "Cutline video editor");
        res.compile().expect("embedding the Windows icon failed");
    }
}
