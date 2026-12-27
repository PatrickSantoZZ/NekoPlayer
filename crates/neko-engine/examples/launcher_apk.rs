//! Builds NekoLauncher's APK from its code (developer tool).
//!
//!     cargo run --example launcher_apk -- <libnekolauncher.so> <key.pem> <out.apk>
//!
//! NekoPlayer does the same before it installs the launcher.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [library, key, out] = args.as_slice() else {
        eprintln!("usage: launcher_apk <libnekolauncher.so> <key.pem> <out.apk>");
        std::process::exit(2);
    };
    let library = std::fs::read(library).expect("launcher library");
    let key = neko_engine::launcher::signing_key(std::path::Path::new(key)).expect("signing key");
    let apk = neko_engine::launcher::build_apk(&library, &key).expect("apk");
    std::fs::write(out, &apk).expect("write apk");
    println!("{out}: {} bytes", apk.len());
}
