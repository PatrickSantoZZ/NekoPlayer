//! Developer measurement: what Android does between "booted" and "ready",
//! and how a game starts. Boots an instance without the player; once a
//! second writes the busiest processes (`top`) to `<out>\top.txt` until Android
//! is set up, then saves Android's log (`logcat-boot.txt`). With a package
//! name it then starts that game, takes a screenshot every 2 s
//! (`game-<seconds>.png`) and saves the log again (`logcat-game.txt`).
//! `startup_probe <NekoPlayer folder> <instance> <out dir> [package [seconds]]`
//!
//! Disk reads with times: set `CROSVM_DISK_TRACE=<folder>` (and
//! `CROSVM_DISK_TRACE_SECS`) before running; crosvm picks them up.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use neko_engine::AndroidSpec;
use neko_engine::vm::{AdbdLink, Vm};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let layout = neko_paths::Layout::at(PathBuf::from(&args[0]));
    let instance = &args[1];
    let out = PathBuf::from(&args[2]);
    let game = args.get(3).cloned();
    let game_secs: u64 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(120);
    fs::create_dir_all(&out)?;
    let spec = spec_of(&layout.instance(instance).join("instance.toml"));

    let t0 = Instant::now();
    let mut vm = Vm::start(&layout, instance, &spec)?;
    while !vm.boot_completed() {
        if vm.has_exited() {
            return Err("crosvm ended during the boot".into());
        }
        sleep(Duration::from_millis(100));
    }
    let booted = t0.elapsed();
    println!("booted   {:6.1} s", booted.as_secs_f64());
    let link = vm.adbd().ok_or("no adbd")?.another();
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = spawn_top(link.another(), out.join("top.txt"), t0, stop.clone());
    vm.after_boot();
    while vm.ready_after().is_none() {
        if t0.elapsed() > Duration::from_secs(300) {
            return Err("not set up after 5 minutes".into());
        }
        sleep(Duration::from_millis(100));
    }
    println!("ready    {:6.1} s", t0.elapsed().as_secs_f64());
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    save(&link, "logcat -d -b main,system,events -v monotonic", &out.join("logcat-boot.txt"));
    save(&link, "cat /proc/uptime", &out.join("uptime-at-ready.txt"));

    if let Some(package) = game {
        // Let the boot readahead and Android's after-boot work settle, as when a
        // player looks at the home screen for a moment.
        sleep(Duration::from_secs(10));
        save(&link, "logcat -c", &out.join("logcat-cleared.txt"));
        let launched = t0.elapsed();
        println!("launch   {:6.1} s  {package}", launched.as_secs_f64());
        let _ = link.with(|a| a.shell(&format!("monkey -p {package} -c android.intent.category.LAUNCHER 1")));
        let stop = Arc::new(AtomicBool::new(false));
        let sampler = spawn_sampler(
            link.another(),
            out.join("top-game.txt"),
            t0,
            stop.clone(),
            format!("p=$(pidof {package}); [ -n \"$p\" ] && top -H -b -n 1 -m 8 -p $p -o TID,S,%CPU,TIME+,CMD -s 3 | tail -n 9; grep -E '^(pgpgin|pswpin) ' /proc/vmstat; head -1 /proc/stat"),
        );
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(game_secs) {
            let tick = Instant::now();
            let second = start.elapsed().as_secs();
            let _ = screenshot(&link, &out.join(format!("game-{second:03}.png")));
            sleep(Duration::from_secs(2).saturating_sub(tick.elapsed()));
        }
        stop.store(true, Ordering::Relaxed);
        let _ = sampler.join();
        save(&link, "logcat -d -b main,system,events -v monotonic", &out.join("logcat-game.txt"));
        save(&link, "cat /proc/uptime", &out.join("uptime-at-game-end.txt"));
    }

    sleep(Duration::from_secs(5));
    vm.shut_down();
    drop(vm);
    let report = layout.instance(instance).join("vm").join("last-boot.txt");
    print!("{}", fs::read_to_string(report).unwrap_or_default());
    Ok(())
}

/// Every second until `stop`: the busiest processes, with the time since `t0`.
fn spawn_top(link: AdbdLink, file: PathBuf, t0: Instant, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    spawn_sampler(
        link,
        file,
        t0,
        stop,
        "top -b -n 1 -m 8 -o PID,S,%CPU,TIME+,ARGS -s 3 | tail -n 9; grep -E '^(pgpgin|pswpin) ' /proc/vmstat".to_owned(),
    )
}

/// Every second until `stop`: the output of `command`, with the time since `t0`.
fn spawn_sampler(link: AdbdLink, file: PathBuf, t0: Instant, stop: Arc<AtomicBool>, command: String) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let Ok(mut f) = fs::File::create(&file) else { return };
        while !stop.load(Ordering::Relaxed) {
            let tick = Instant::now();
            let text = link
                .with(|a| a.shell(&command))
                .unwrap_or_else(|e| format!("error: {e}\n"));
            let _ = writeln!(f, "=== {:.1} s\n{text}", t0.elapsed().as_secs_f64());
            sleep(Duration::from_secs(1).saturating_sub(tick.elapsed()));
        }
    })
}

fn save(link: &AdbdLink, command: &str, file: &Path) {
    let text = link.with(|a| a.shell(command)).unwrap_or_else(|e| format!("error: {e}\n"));
    let _ = fs::write(file, text);
}

fn screenshot(link: &AdbdLink, file: &Path) -> std::io::Result<()> {
    let mut adbd = link.connect_new()?;
    let mut reader = adbd.open_reader("exec:screencap -p")?;
    let mut png = Vec::new();
    reader.read_to_end(&mut png)?;
    fs::write(file, png)
}

/// The `[android]` values of instance.toml that matter for a boot.
fn spec_of(file: &Path) -> AndroidSpec {
    let mut spec = AndroidSpec::default();
    let text = fs::read_to_string(file).unwrap_or_default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let number = value.trim().trim_matches('"').parse::<u32>().ok();
        match (key.trim(), number) {
            ("cores", Some(n)) => spec.cores = n,
            ("ram_mb", Some(n)) => spec.ram_mb = n,
            ("width", Some(n)) => spec.width = n,
            ("height", Some(n)) => spec.height = n,
            ("dpi", Some(n)) => spec.dpi = n,
            ("refresh_rate", Some(n)) => spec.refresh_rate = n,
            ("data_partition_gb", Some(n)) => spec.data_partition_gb = n,
            _ => {}
        }
    }
    spec
}
