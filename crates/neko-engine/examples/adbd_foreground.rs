//! Developer check: which app is in front, as the Discord status sees it.
//! `adbd_foreground <data dir> <instance>`

use neko_engine::vm::ForegroundWatcher;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let mut watcher = ForegroundWatcher::for_link(link);
    let t = std::time::Instant::now();
    println!("{:?} ({} ms)", watcher.check()?, t.elapsed().as_millis());
    let t = std::time::Instant::now();
    println!("{:?} ({} ms, name remembered)", watcher.check()?, t.elapsed().as_millis());
    Ok(())
}
