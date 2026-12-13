//! Developer tool: installs an APK through the private adbd line.
//! `adbd_install <data dir> <instance> <apk>`
use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let t = std::time::Instant::now();
    link.install(&PathBuf::from(&args[2]))?;
    println!("installed in {:.1} s", t.elapsed().as_secs_f64());
    Ok(())
}
