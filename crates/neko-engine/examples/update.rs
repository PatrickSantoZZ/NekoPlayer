//! Tries NekoPlayer's updater without the player window: asks GitHub for the
//! newest release and, with `--install`, downloads, checks and installs it
//! into `<folder>` (a test folder, not the NekoPlayer you are running).
//!
//!     cargo run --release -p neko-engine --example update -- <folder> [--install]

use std::sync::atomic::Ordering;

use neko_engine::setup::Progress;
use neko_engine::update;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let folder = args.get(1).expect("usage: update <folder> [--install]");
    let release = update::latest()?;
    println!(
        "newest release {} ({} bytes), newer than {}: {}",
        release.version,
        release.size,
        env!("CARGO_PKG_VERSION"),
        update::is_newer(&release.version, env!("CARGO_PKG_VERSION"))
    );
    if args.iter().any(|a| a == "--install") {
        let layout = neko_paths::Layout::at(folder);
        let progress = Progress::default();
        let staging = update::download(&layout, &release, &progress)?;
        println!("checked and unpacked ({} bytes)", progress.done.load(Ordering::Relaxed));
        println!("installed {} files", update::install(&layout, &staging)?);
    }
    Ok(())
}
