//! Developer tool: records FPS, CPU and memory once a second (as the
//! performance overlay measures them) and prints a summary at the end.
//! `adbd_record <data dir> <instance> <seconds> <csv file>`
use std::io::Write;

use std::time::{Duration, Instant};

use neko_engine::vm::StatsSampler;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let seconds: u64 = args[2].parse().unwrap_or(300);
    let mut csv = std::fs::File::create(&args[3])?;
    writeln!(csv, "second,fps,cpu_percent,ram_used_mb")?;
    let mut sampler = StatsSampler::for_link(link);
    let (mut fps, mut cpu) = (Vec::new(), Vec::new());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let tick = Instant::now();
        if let Ok(s) = sampler.sample() {
            let second = start.elapsed().as_secs();
            let f = s.fps.map_or(String::new(), |f| format!("{f:.1}"));
            let c = s.cpu_percent.map_or(String::new(), |c| format!("{c:.1}"));
            writeln!(csv, "{second},{f},{c},{}", s.ram_used_mb)?;
            fps.extend(s.fps);
            cpu.extend(s.cpu_percent);
        }
        std::thread::sleep(Duration::from_secs(1).saturating_sub(tick.elapsed()));
    }
    let summary = |name: &str, v: &mut Vec<f32>| {
        if v.is_empty() {
            return;
        }
        v.sort_by(f32::total_cmp);
        let avg = v.iter().sum::<f32>() / v.len() as f32;
        let low5 = v[..(v.len() / 20).max(1)].iter().sum::<f32>() / (v.len() / 20).max(1) as f32;
        println!("{name}: avg {avg:.1} | min {:.1} | worst 5 % avg {low5:.1} | max {:.1} ({} s)", v[0], v[v.len() - 1], v.len());
    };
    summary("FPS", &mut fps);
    summary("CPU %", &mut cpu);
    Ok(())
}
