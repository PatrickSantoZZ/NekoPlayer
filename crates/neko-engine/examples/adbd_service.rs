//! Developer check: asks adbd for a service (e.g. "root:"). `adbd_service <data dir> <instance> <service>`

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    print!("{}", link.with(|a| a.service(&args[2]))?);
    Ok(())
}
