//! Puts the icon and version into the Windows program.
fn main() {
    println!("cargo:rerun-if-changed=../../assets/riffle.ico");
    #[cfg(windows)]
    {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("../../assets/riffle.ico").set("ProductName", "Riffle").set("FileDescription", "Riffle");
        if let Err(e) = r.compile() {
            println!("cargo:warning=no icon: {e}");
        }
    }
}
