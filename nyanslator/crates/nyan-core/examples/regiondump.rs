//! Developer tool: translates regions of an ARM64 library file without
//! running them and prints the x86 code, for judging what the translator
//! emits for hot code. Loads the file's PT_LOAD segments at their virtual
//! addresses, then for each address (hex, relative to the library):
//!   regiondump <lib.so> <out dir> <vaddr>...
//! writes <out dir>/<vaddr>.bin (raw x86) and <vaddr>.map (offset -> vaddr).
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).expect("library");
    let out = std::path::Path::new(&args[2]);
    let u16_at = |o: usize| u16::from_le_bytes(file[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(file[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(file[o..o + 8].try_into().unwrap()) as usize;
    let (phoff, phentsize, phnum) = (u64_at(0x20), u16_at(0x36), u16_at(0x38));
    let mut segs = Vec::new();
    let mut top = 0;
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(ph) == 1 {
            let (off, vaddr, filesz, memsz) = (u64_at(ph + 8), u64_at(ph + 16), u64_at(ph + 32), u64_at(ph + 40));
            segs.push((off, vaddr, filesz));
            top = top.max(vaddr + memsz);
        }
    }
    let mut image = vec![0u8; top + 4096];
    for (off, vaddr, filesz) in segs {
        image[vaddr..vaddr + filesz].copy_from_slice(&file[off..off + filesz]);
    }
    let base = image.as_ptr() as u64;
    let mut jit = nyan_core::jit::Jit::with_capacity(64 << 20);
    for a in &args[3..] {
        let vaddr = u64::from_str_radix(a.trim_start_matches("0x"), 16).unwrap();
        let (code, insns) = jit.inspect(base + vaddr);
        std::fs::write(out.join(format!("{vaddr:x}.bin")), &code).unwrap();
        let mut m = std::fs::File::create(out.join(format!("{vaddr:x}.map"))).unwrap();
        for (o, pc) in insns {
            writeln!(m, "{o:x} {:x}", pc - base).unwrap();
        }
        println!("{vaddr:x}: {} bytes of x86 code", code.len());
    }
}
