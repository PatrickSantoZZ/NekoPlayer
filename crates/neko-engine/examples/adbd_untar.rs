//! Developer tool: unpacks a tar stream from standard input into a folder in
//! Android, through the private adbd line (e.g. game data from another
//! emulator). `adbd_untar <data dir> <instance> <target folder> < data.tar`
use std::io::Read;

/// Counts what passes through, for the speed report.
struct Counting<R> {
    inner: R,
    bytes: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let mut input = Counting { inner: std::io::stdin().lock(), bytes: 0 };
    let t = std::time::Instant::now();
    link.unpack_tar(&args[2], &mut input)?;
    let secs = t.elapsed().as_secs_f64();
    let mb = input.bytes as f64 / 1e6;
    println!("{mb:.1} MB in {secs:.1} s = {:.2} MB/s", mb / secs);
    Ok(())
}
