//! Developer check: copies a file into Android's Download folder through the
//! private adbd line and reports the speed.
//! `adbd_push <data dir> <instance> <file> [android folder, default Download]`
use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let file = PathBuf::from(&args[2]);
    let size = std::fs::metadata(&file)?.len() as f64;
    let t = std::time::Instant::now();
    match args.get(3) {
        Some(dir) => link.with(|a| a.push(&file, dir))?,
        None => link.push_to_downloads(&file)?,
    }
    let secs = t.elapsed().as_secs_f64();
    println!("{:.1} MB in {secs:.1} s = {:.2} MB/s", size / 1e6, size / 1e6 / secs);
    Ok(())
}
