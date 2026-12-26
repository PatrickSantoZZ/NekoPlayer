//! Developer tool: which instructions of real ARM64 libraries the decoder does
//! not know yet, and how often each occurs.
//!
//! `coverage <out-prefix> <lib.so>...` decodes every word of the code
//! sections and writes `<out-prefix>.bin` (each unknown instruction word once)
//! and `<out-prefix>.txt` (word, count, libraries), for naming with
//! llvm-objdump. Prints totals per library.

use std::collections::HashMap;
use std::io::Write;

use nyan_core::decode::{Insn, decode};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (prefix, libs) = args.split_first().expect("usage: coverage <out-prefix> <lib.so>...");
    let mut unknown: HashMap<u32, (u64, Vec<String>)> = HashMap::new();
    let (mut all_total, mut all_unknown) = (0u64, 0u64);
    for path in libs {
        let b = std::fs::read(path)?;
        if b.len() < 64 || &b[..4] != b"\x7fELF" || u16::from_le_bytes([b[18], b[19]]) != 183 {
            continue;
        }
        let name = path.rsplit(['/', '\\']).next().unwrap().to_owned();
        // Code sections (SHF_EXECINSTR): segments also hold read-only data in
        // older libraries.
        let shoff = u64::from_le_bytes(b[40..48].try_into().unwrap()) as usize;
        let shnum = u16::from_le_bytes([b[60], b[61]]) as usize;
        let (mut total, mut unk) = (0u64, 0u64);
        for i in 0..shnum {
            let sh = shoff + i * 64;
            if sh + 64 > b.len() {
                break;
            }
            let ty = u32::from_le_bytes(b[sh + 4..sh + 8].try_into().unwrap());
            let flags = u64::from_le_bytes(b[sh + 8..sh + 16].try_into().unwrap());
            if ty != 1 || flags & 4 == 0 {
                continue; // SHT_PROGBITS with SHF_EXECINSTR
            }
            let off = u64::from_le_bytes(b[sh + 24..sh + 32].try_into().unwrap()) as usize;
            let size = u64::from_le_bytes(b[sh + 32..sh + 40].try_into().unwrap()) as usize;
            for w in b[off..(off + size).min(b.len())].chunks_exact(4) {
                let w = u32::from_le_bytes(w.try_into().unwrap());
                total += 1;
                if let Insn::Undefined(_) = decode(w) {
                    unk += 1;
                    let e = unknown.entry(w).or_insert((0, Vec::new()));
                    e.0 += 1;
                    if !e.1.contains(&name) {
                        e.1.push(name.clone());
                    }
                }
            }
        }
        println!("{name:40} {total:>10} words  {unk:>9} unknown ({:.2} %)", 100.0 * unk as f64 / total.max(1) as f64);
        all_total += total;
        all_unknown += unk;
    }
    println!("{:40} {all_total:>10} words  {all_unknown:>9} unknown ({:.2} %), {} distinct", "ALL", 100.0 * all_unknown as f64 / all_total.max(1) as f64, unknown.len());
    let mut words: Vec<(&u32, &(u64, Vec<String>))> = unknown.iter().collect();
    words.sort_by_key(|(w, _)| **w);
    let mut bin = std::fs::File::create(format!("{prefix}.bin"))?;
    let mut txt = std::fs::File::create(format!("{prefix}.txt"))?;
    for (w, (n, libs)) in words {
        bin.write_all(&w.to_le_bytes())?;
        writeln!(txt, "{w:08x} {n} {}", libs.join(","))?;
    }
    Ok(())
}
