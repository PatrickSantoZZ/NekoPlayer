//! nyan-run: runs a static ARM64 Linux program through Nyanslator.
//!
//! `nyan-run <program> [args...]`, inside Android (x86-64), as any user.
//! The developer's test bench: the same program runs under Google's
//! translator (Android starts ARM64 programs through it by itself), so both
//! outputs and times can be compared directly.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod elf;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod sys;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod syscalls;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() {
    use nyan_core::interp::{Cpu, Stop};

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("usage: nyan-run <arm64 program> [args...]");
        std::process::exit(2);
    }
    let image = match std::fs::read(&args[0]) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("nyan-run: {}: {e}", args[0]);
            std::process::exit(1);
        }
    };
    let loaded = match elf::load(&image) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("nyan-run: {}: {e}", args[0]);
            std::process::exit(1);
        }
    };
    let env: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
    let mut cpu = Cpu::default();
    cpu.sp = elf::build_stack(&loaded, &args, &env);
    cpu.pc = loaded.entry;

    // NYAN_EXACT_NAN=1: A64's NaN rules for arithmetic (default: x86's, see nyan_core::fp).
    nyan_core::fp::set_exact_nan(std::env::var_os("NYAN_EXACT_NAN").is_some());
    // NYAN_INTERP=1: the reference interpreter instead of the translator.
    let interp = std::env::var_os("NYAN_INTERP").is_some();
    let mut jit = nyan_core::jit::Jit::new();
    loop {
        let stop = if interp { unsafe { cpu.run(u64::MAX) } } else { unsafe { jit.run(&mut cpu) } };
        if std::env::var_os("NYAN_STATS").is_some() && matches!(stop, Stop::Svc(_)) && matches!(cpu.x[8], 93 | 94) {
            eprintln!("nyan-run: {:?}", jit.stats);
        }
        match stop {
            Stop::Svc(_) => syscalls::handle(&mut cpu),
            Stop::Undefined { pc, word } => {
                eprintln!("nyan-run: unsupported instruction {word:#010x} at {pc:#x}");
                eprintln!("{cpu:x?}");
                std::process::exit(132);
            }
            Stop::Budget => {}
            Stop::Foreign(pc) => {
                eprintln!("nyan-run: jump to non-ARM code at {pc:#x}");
                std::process::exit(132);
            }
        }
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("nyan-run runs inside x86-64 Linux/Android only");
    std::process::exit(2);
}
