//! Developer check: takes a few performance samples (FPS, CPU, memory) from a
//! running instance, as the performance overlay does. `adbd_stats <data dir> <instance>`

use neko_engine::vm::StatsSampler;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let mut sampler = StatsSampler::for_link(link);
    for _ in 0..4 {
        let t = std::time::Instant::now();
        println!("{:?} ({} ms)", sampler.sample()?, t.elapsed().as_millis());
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    Ok(())
}
