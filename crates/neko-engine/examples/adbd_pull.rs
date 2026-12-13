//! Developer tool: copies a file from Android to the PC through the private
//! adbd line. `adbd_pull <data dir> <instance> <android path> <pc file>`

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    let mut adbd = link.connect_new()?;
    let mut reader = adbd.open_reader(&format!("exec:cat '{}'", args[2].replace('\'', "")))?;
    let copied = std::io::copy(&mut reader, &mut std::fs::File::create(&args[3])?)?;
    println!("{copied} bytes");
    Ok(())
}
