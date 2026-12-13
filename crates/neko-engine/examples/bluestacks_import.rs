//! Developer check: the BlueStacks import without the player window.
//! `bluestacks_import <data dir> <instance>` lists BlueStacks' apps,
//! `bluestacks_import <data dir> <instance> <package>` moves one over.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use neko_engine::bluestacks::{self, Progress, Source};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let found = bluestacks::find().ok_or_else(|| std::io::Error::other("BlueStacks not found"))?;
    println!("ADB switch on: {}", found.adb_enabled);
    let instance = found.instances.first().ok_or_else(|| std::io::Error::other("no instance"))?;
    println!("instance {} ({}), ports {:?}", instance.id, instance.name, instance.ports);
    let mut source = Source::connect(instance, link.key())?;
    if let Ok(command) = std::env::var("BS_SHELL") {
        print!("{:?}", source.shell(&command)?);
        return Ok(());
    }
    // BS_READ=<folder in BlueStacks> only reads it as tar (speed of the source side).
    if let Ok(from) = std::env::var("BS_READ") {
        let start = Instant::now();
        let mut adbd = neko_engine::vm::Adbd::connect_tcp(([127, 0, 0, 1], instance.ports[0]).into(), link.key())?;
        let mut reader = adbd.open_reader(&format!("exec:tar -c -f - -C {from} . 2>/dev/null"))?;
        let bytes = std::io::copy(&mut reader, &mut std::io::sink())?;
        let secs = start.elapsed().as_secs_f64();
        println!("read {:.1} MB in {secs:.1} s ({:.0} MB/s)", bytes as f64 / 1e6, bytes as f64 / 1e6 / secs);
        return Ok(());
    }
    // BS_TAR=<folder in BlueStacks>:<folder in NekoPlayer> copies one folder.
    if let Ok(spec) = std::env::var("BS_TAR") {
        let (from, to) = spec.split_once(':').ok_or_else(|| std::io::Error::other("BS_TAR=from:to"))?;
        let files = source.shell(&format!("find {from} -type f | wc -l"))?.trim().parse().unwrap_or(0);
        let progress = Progress::default();
        let start = Instant::now();
        source.copy_folder(from, &link, to, files, &progress)?;
        let bytes = progress.bytes.load(Ordering::Relaxed);
        let secs = start.elapsed().as_secs_f64();
        println!("{files} files, {:.1} MB in {secs:.1} s ({:.0} MB/s)", bytes as f64 / 1e6, bytes as f64 / 1e6 / secs);
        return Ok(());
    }
    let apps = source.apps()?;
    let Some(package) = args.get(2) else {
        for app in &apps {
            println!("{} {} - {:.2} GB, {} APK", app.package, app.version, app.bytes() as f64 / 1e9, app.apks.len());
        }
        return Ok(());
    };
    let app = apps.iter().find(|a| &a.package == package).ok_or_else(|| std::io::Error::other("no such app"))?;
    let progress = Arc::new(Progress::default());
    let total = app.bytes();
    let watch = Arc::clone(&progress);
    std::thread::spawn(move || {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(5));
            let done = watch.bytes.load(Ordering::Relaxed);
            let secs = start.elapsed().as_secs_f64();
            println!("{:.2} / {:.2} GB ({:.0} MB/s)", done as f64 / 1e9, total as f64 / 1e9, done as f64 / 1e6 / secs);
        }
    });
    let start = Instant::now();
    source.import(app, &link, &progress)?;
    println!("done in {:.0} s", start.elapsed().as_secs_f64());
    Ok(())
}
