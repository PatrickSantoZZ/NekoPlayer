//! Fetches Google's parts for NekoPlayer's own engine from the command line,
//! the same way the player's setup assistant does (for developers and tests).
//!
//! `cargo run --release -p neko-engine --example setup_engine -- <NekoPlayer folder> [--accept-android-sdk-license]`
//!
//! Without the switch it only shows what would be downloaded and Google's license.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use neko_engine::AndroidSpec;
use neko_engine::setup::{self, Progress};
use neko_paths::Layout;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(root) = args.first() else {
        eprintln!("usage: setup_engine <NekoPlayer folder> [--accept-android-sdk-license]");
        std::process::exit(2);
    };
    let accepted = args.iter().any(|a| a == "--accept-android-sdk-license");
    let layout = Layout::at(root);
    let spec = AndroidSpec::default();

    let missing = setup::missing(&layout, &spec);
    if missing.is_empty() {
        setup::ensure_adb_key(&layout).expect("ADB key");
        println!("Everything is there.");
        return;
    }
    let plan = setup::plan(&spec, &missing).unwrap_or_else(|e| fail(&e));
    for part in &plan.parts {
        println!("{:?} {}: {:.0} MB", part.kind, part.revision, part.size as f64 / 1e6);
    }
    if !accepted {
        for license in &plan.licenses {
            println!("\n--- {} ---\n{}", license.id, license.text);
        }
        println!("\nRead Google's license above, then run again with --accept-android-sdk-license.");
        std::process::exit(2);
    }

    let progress = Progress::default();
    let started = Instant::now();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| setup::install(&layout, &plan, &progress));
        while !worker.is_finished() {
            std::thread::sleep(Duration::from_millis(200));
            if started.elapsed().as_millis() % 3000 < 200 {
                let (done, total) = (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
                println!(
                    "[{:>4}s] part {} {:?}: {:.0} / {:.0} MB",
                    started.elapsed().as_secs(),
                    progress.part.load(Ordering::Relaxed) + 1,
                    progress.phase(),
                    done as f64 / 1e6,
                    total as f64 / 1e6
                );
            }
        }
        worker.join().expect("install thread").unwrap_or_else(|e| fail(&e));
    });
    println!("Done in {} s.", started.elapsed().as_secs());
}

fn fail(error: &std::io::Error) -> ! {
    eprintln!("error: {error}");
    std::process::exit(1);
}
