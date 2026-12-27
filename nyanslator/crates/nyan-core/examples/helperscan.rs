//! Developer tool: translates the whole executable part of an ARM64
//! library without running it, region after region, so that every
//! instruction the translator hands to the interpreter shows up (run with
//! NYAN_TRACE_HELPER=1, stderr to a file):
//!   helperscan <lib.so> [<from> <to>]   (hex addresses, e.g. .text)
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).expect("library");
    let u16_at = |o: usize| u16::from_le_bytes(file[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(file[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(file[o..o + 8].try_into().unwrap()) as usize;
    let (phoff, phentsize, phnum) = (u64_at(0x20), u16_at(0x36), u16_at(0x38));
    let mut segs = Vec::new();
    let mut exec = Vec::new();
    let mut top = 0;
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(ph) == 1 {
            let (off, vaddr, filesz, memsz) = (u64_at(ph + 8), u64_at(ph + 16), u64_at(ph + 32), u64_at(ph + 40));
            segs.push((off, vaddr, filesz));
            if u32_at(ph + 4) & 1 != 0 {
                exec.push((vaddr, vaddr + filesz));
            }
            top = top.max(vaddr + memsz);
        }
    }
    let mut image = vec![0u8; top + 4096];
    for (off, vaddr, filesz) in segs {
        image[vaddr..vaddr + filesz].copy_from_slice(&file[off..off + filesz]);
    }
    let base = image.as_ptr() as u64;
    println!("base {base:#x}");
    let mut jit = nyan_core::jit::Jit::with_capacity(512 << 20);
    let (mut regions, mut used) = (0u64, 0usize);
    if args.len() >= 4 {
        let h = |s: &str| usize::from_str_radix(s.trim_start_matches("0x"), 16).unwrap();
        exec = vec![(h(&args[2]), h(&args[3]))];
    }
    for (lo, hi) in exec {
        let mut done = vec![false; (hi - lo) / 4 + 1];
        let mut a = lo & !3;
        while a + 4 <= hi {
            if !done[(a - lo) / 4] {
                let (code, insns) = jit.inspect(base + a as u64);
                for (_, pc) in insns {
                    let v = (pc - base) as usize;
                    if (lo..hi).contains(&v) {
                        done[(v - lo) / 4] = true;
                    }
                }
                done[(a - lo) / 4] = true;
                regions += 1;
                used += code.len();
                if used > 400 << 20 {
                    jit = nyan_core::jit::Jit::with_capacity(512 << 20);
                    used = 0;
                }
            }
            a += 4;
        }
    }
    println!("{regions} regions");
}
