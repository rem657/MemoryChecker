fn main() {
    // Raw disk access needs administrator rights: Windows asks for them when the window is opened.
    for arg in ["/MANIFEST:EMBED", "/MANIFESTUAC:level='requireAdministrator' uiAccess='false'"] {
        println!("cargo:rustc-link-arg-bin=memorychecker-gui={arg}");
    }
}
