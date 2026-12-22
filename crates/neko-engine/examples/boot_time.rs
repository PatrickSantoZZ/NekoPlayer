//! Developer measurement: boots an instance without the player, prints when
//! Android had booted and was set up (network), then shuts Android down.
//! `boot_time <NekoPlayer folder> <instance>`; the readahead switches
//! `NEKO_READAHEAD=off|wait` and `NEKO_READAHEAD_RECORD=1` apply.

use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use neko_engine::AndroidSpec;
use neko_engine::vm::Vm;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let layout = neko_paths::Layout::at(PathBuf::from(&args[0]));
    let instance = &args[1];
    let spec = spec_of(&layout.instance(instance).join("instance.toml"));

    let t0 = Instant::now();
    let mut vm = Vm::start(&layout, instance, &spec)?;
    while !vm.boot_completed() {
        if vm.has_exited() {
            return Err("crosvm ended during the boot".into());
        }
        sleep(Duration::from_millis(100));
    }
    println!("booted   {:6.1} s", t0.elapsed().as_secs_f64());
    vm.after_boot();
    while vm.ready_after().is_none() {
        if t0.elapsed() > Duration::from_secs(300) {
            return Err("not set up after 5 minutes".into());
        }
        sleep(Duration::from_millis(100));
    }
    println!("ready    {:6.1} s", t0.elapsed().as_secs_f64());
    // The boot report and a recording are written a few seconds after "ready".
    sleep(Duration::from_secs(8));
    vm.shut_down();
    drop(vm);
    let report = layout.instance(instance).join("vm").join("last-boot.txt");
    print!("{}", std::fs::read_to_string(report).unwrap_or_default());
    Ok(())
}

/// The `[android]` values of instance.toml that matter for a boot.
fn spec_of(file: &std::path::Path) -> AndroidSpec {
    let mut spec = AndroidSpec::default();
    let text = std::fs::read_to_string(file).unwrap_or_default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"');
        let number = value.parse::<u32>().ok();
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
