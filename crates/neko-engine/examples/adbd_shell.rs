//! Developer check: runs a shell command in a running crosvm instance through
//! the private adbd line. `adbd_shell <data dir> <instance> <command>`

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let link = neko_engine::vm::adbd_link_in(std::path::Path::new(&args[0]), &args[1])?;
    print!("{}", link.with(|a| a.shell(&args[2..].join(" ")))?);
    Ok(())
}
