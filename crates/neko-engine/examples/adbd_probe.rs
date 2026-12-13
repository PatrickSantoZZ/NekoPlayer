//! Developer check: signs in to adbd of a running crosvm instance the way the
//! player does and runs a few commands. `cargo run --example adbd_probe -- <data dir> <instance>`
use std::path::PathBuf;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let data = PathBuf::from(args.next().expect("data folder"));
    let instance = args.next().unwrap_or_else(|| "main".into());
    let link = neko_engine::vm::adbd_link_in(&data, &instance)?;
    let started = std::time::Instant::now();
    let version = link.with(|a| a.shell("getprop ro.build.version.release; id -un"))?;
    println!("connected in {:?}: {}", started.elapsed(), version.trim().replace('\n', " / "));
    let volume = link.media_volume()?;
    println!("media volume {}/{}", volume.level, volume.max);
    link.set_media_volume(volume.max / 2)?;
    println!("after set: {:?}", link.media_volume()?);
    link.set_media_volume(volume.level)?;
    println!("restored: {:?}", link.media_volume()?);
    Ok(())
}
