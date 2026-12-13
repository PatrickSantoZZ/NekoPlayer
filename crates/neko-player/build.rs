//! Puts NekoPlayer's icon and name into NekoPlayer.exe (Windows resources), so
//! Explorer and the taskbar show the kitty instead of the generic program icon.

fn main() {
    const ICON: &str = "../../assets/branding/nekoplayer.ico";
    println!("cargo:rerun-if-changed={ICON}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resources = winresource::WindowsResource::new();
        // Resource id 1: the first icon, which Explorer shows for the exe.
        resources.set_icon_with_id(ICON, "1");
        resources.set("ProductName", "NekoPlayer");
        resources.set("FileDescription", "NekoPlayer");
        resources.set("OriginalFilename", "NekoPlayer.exe");
        // The same name as the Required Notice in NOTICE.md (GitHub handle).
        resources.set("CompanyName", "PatrickSantoZZ");
        resources.set("LegalCopyright", "Copyright 2026 PatrickSantoZZ. PolyForm Noncommercial 1.0.0");
        resources.compile().expect("Windows resources for NekoPlayer.exe");
    }
}
