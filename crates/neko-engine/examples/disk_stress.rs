//! Developer check for the disk path (crosvm's read cache): boots an instance,
//! writes more random data than Android's memory holds, notes checksums while
//! the data is fresh, overwrites parts of it, pushes it out of Android's memory
//! again and checks every file against its checksum. Then shuts down.
//! `disk_stress <NekoPlayer folder> <instance>` (use a test instance with little
//! RAM, e.g. `ram_mb = 2048` in its instance.toml).

use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use neko_engine::AndroidSpec;
use neko_engine::vm::Vm;

/// Shell script run in Android; prints "BAD <file>" for every mismatch and
/// "DONE <n> checked" at the end.
const SCRIPT: &str = r#"
cd /data/local/tmp || exit 1
rm -f st_*.bin st_sums
mk() { dd if=/dev/urandom of=$1 bs=1M count=$2 2>/dev/null; md5sum $1 >> st_sums; }
for i in 1 2 3 4; do mk st_$i.bin 600; done
check() { n=0; while read sum f; do n=$((n+1)); [ "$(md5sum $f | cut -d' ' -f1)" = "$sum" ] || echo BAD $f; done < st_sums; echo "checked $n"; }
check
# overwrite parts in place (crosses chunk borders), note the new sums
for i in 1 2; do
  dd if=/dev/urandom of=st_$i.bin bs=4k count=3000 seek=$((i*7777)) conv=notrunc 2>/dev/null
  dd if=/dev/urandom of=st_$i.bin bs=1M count=40 seek=$((i*90)) conv=notrunc 2>/dev/null
done
grep -v -E 'st_(1|2)\.bin' st_sums > st_new; md5sum st_1.bin st_2.bin >> st_new; mv st_new st_sums
for i in 5 6; do mk st_$i.bin 600; done
check
rm -f st_3.bin st_4.bin; grep -v -E 'st_(3|4)\.bin' st_sums > st_new; mv st_new st_sums
for i in 7 8; do mk st_$i.bin 600; done
check
rm -f st_*.bin st_sums
echo DONE
"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let layout = neko_paths::Layout::at(PathBuf::from(&args[0]));
    let instance = &args[1];
    let mut spec = AndroidSpec::default();
    if let Ok(text) = std::fs::read_to_string(layout.instance(instance).join("instance.toml")) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=')
                && let Ok(n) = v.trim().parse::<u32>()
            {
                match k.trim() {
                    "ram_mb" => spec.ram_mb = n,
                    "cores" => spec.cores = n,
                    "data_partition_gb" => spec.data_partition_gb = n,
                    _ => {}
                }
            }
        }
    }
    let t0 = Instant::now();
    let mut vm = Vm::start(&layout, instance, &spec)?;
    while !vm.boot_completed() {
        if vm.has_exited() {
            return Err("crosvm ended during the boot".into());
        }
        sleep(Duration::from_millis(200));
    }
    println!("booted after {:.0} s", t0.elapsed().as_secs_f64());
    vm.after_boot();
    while vm.ready_after().is_none() && t0.elapsed() < Duration::from_secs(400) {
        sleep(Duration::from_millis(200));
    }
    let link = vm.adbd().ok_or("no adbd")?.another();
    let t1 = Instant::now();
    let out = link.with(|a| a.shell(SCRIPT))?;
    println!("{}", out.trim());
    println!("stress took {:.0} s", t1.elapsed().as_secs_f64());
    let ok = out.contains("DONE") && !out.contains("BAD");
    println!("{}", if ok { "RESULT: OK" } else { "RESULT: FAILED" });
    vm.shut_down();
    drop(vm);
    Ok(())
}
