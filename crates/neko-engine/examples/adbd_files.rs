//! Developer check: copies a file and installs an APK through the private adbd line.
//! `cargo run --example adbd_files -- <data dir> <instance> <file> <apk>`
use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let file = PathBuf::from(&args[2]);
    let t = std::time::Instant::now();
    link.push_to_downloads(&file)?;
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    println!("pushed in {:?}: {}", t.elapsed(), link.with(|a| a.shell(&format!("ls -l /sdcard/Download/{name}")))?.trim());
    let t = std::time::Instant::now();
    link.install(&PathBuf::from(&args[3]))?;
    println!("installed in {:?}", t.elapsed());
    Ok(())
}
