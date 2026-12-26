//! Developer tool: how often each general register is used in the code
//! sections of ARM64 libraries (for choosing the translator's fixed registers).
//! `regstats <lib.so>...`

fn main() -> std::io::Result<()> {
    let mut uses = [0u64; 32];
    let mut total = 0u64;
    for path in std::env::args().skip(1) {
        let b = std::fs::read(&path)?;
        if b.len() < 64 || &b[..4] != b"\x7fELF" {
            continue;
        }
        let shoff = u64::from_le_bytes(b[40..48].try_into().unwrap()) as usize;
        let shnum = u16::from_le_bytes([b[60], b[61]]) as usize;
        for i in 0..shnum {
            let sh = shoff + i * 64;
            let ty = u32::from_le_bytes(b[sh + 4..sh + 8].try_into().unwrap());
            let flags = u64::from_le_bytes(b[sh + 8..sh + 16].try_into().unwrap());
            if ty != 1 || flags & 4 == 0 {
                continue;
            }
            let off = u64::from_le_bytes(b[sh + 24..sh + 32].try_into().unwrap()) as usize;
            let size = u64::from_le_bytes(b[sh + 32..sh + 40].try_into().unwrap()) as usize;
            for c in b[off..(off + size).min(b.len())].chunks_exact(4) {
                total += 1;
                nyan_core::jit::guest_regs(u32::from_le_bytes(c.try_into().unwrap()), &mut |r, _| uses[r as usize] += 1);
            }
        }
    }
    let mut order: Vec<usize> = (0..32).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(uses[i]));
    for i in order {
        let name = if i == 31 { "sp".to_owned() } else { format!("x{i}") };
        println!("{name:>4} {:6.2} per 100 instructions", 100.0 * uses[i] as f64 / total as f64);
    }
    Ok(())
}
