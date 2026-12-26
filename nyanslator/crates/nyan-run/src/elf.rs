//! Loads a static ARM64 ELF program and builds its initial stack.

use crate::sys;

pub struct Loaded {
    pub entry: u64,
    pub phdr: u64,
    pub phnum: u64,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

const PAGE: u64 = 4096;

pub fn load(image: &[u8]) -> Result<Loaded, String> {
    if image.len() < 64 || &image[..4] != b"\x7fELF" || image[4] != 2 || image[5] != 1 {
        return Err("not a 64-bit little-endian ELF file".into());
    }
    if u16_at(image, 18) != 183 {
        return Err("not an ARM64 program".into());
    }
    let kind = u16_at(image, 16);
    if kind != 2 {
        return Err("only static programs (ET_EXEC) for now".into());
    }
    let entry = u64_at(image, 24);
    let phoff = u64_at(image, 32) as usize;
    let phentsize = u16_at(image, 54) as usize;
    let phnum = u16_at(image, 56) as usize;
    let mut phdr_addr = 0;
    for i in 0..phnum {
        let p = phoff + i * phentsize;
        let p_type = u32_at(image, p);
        let offset = u64_at(image, p + 8);
        let vaddr = u64_at(image, p + 16);
        let filesz = u64_at(image, p + 32);
        let memsz = u64_at(image, p + 40);
        if p_type == 6 {
            phdr_addr = vaddr; // PT_PHDR
        }
        if p_type != 1 || memsz == 0 {
            continue; // PT_LOAD only
        }
        let start = vaddr & !(PAGE - 1);
        let end = (vaddr + memsz).div_ceil(PAGE) * PAGE;
        // Segments may share a page: map what is not mapped yet.
        let mut a = start;
        while a < end {
            match sys::mmap_anon(a, PAGE) {
                Ok(_) | Err(17) => {} // EEXIST: an earlier segment mapped this page
                Err(e) => return Err(format!("cannot map {a:#x} (error {e})")),
            }
            a += PAGE;
        }
        let file = image
            .get(offset as usize..(offset + filesz) as usize)
            .ok_or("segment outside the file")?;
        unsafe { std::ptr::copy_nonoverlapping(file.as_ptr(), vaddr as *mut u8, file.len()) };
        if phoff as u64 >= offset && (phoff + phnum * phentsize) as u64 <= offset + filesz && phdr_addr == 0 {
            phdr_addr = vaddr + (phoff as u64 - offset);
        }
    }
    Ok(Loaded { entry, phdr: phdr_addr, phnum: phnum as u64 })
}

/// Builds the initial stack (argc, argv, envp, auxv) and returns sp.
pub fn build_stack(l: &Loaded, args: &[String], env: &[String]) -> u64 {
    const SIZE: u64 = 8 << 20;
    let base = sys::mmap_anon(0, SIZE).expect("stack");
    let mut top = base + SIZE;
    let mut put = |bytes: &[u8]| -> u64 {
        top -= bytes.len() as u64;
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), top as *mut u8, bytes.len()) };
        top
    };
    let random = put(&[0x6e, 0x79, 0x61, 0x6e, 0x73, 0x6c, 0x61, 0x74, 0x6f, 0x72, 0x21, 0x5e, 0x2e, 0x5e, 0x21, 0x00]);
    let platform = put(b"aarch64\0");
    let argp: Vec<u64> = args.iter().map(|a| put(&[a.as_bytes(), b"\0"].concat())).collect();
    let envp: Vec<u64> = env.iter().map(|e| put(&[e.as_bytes(), b"\0"].concat())).collect();
    let aux: [(u64, u64); 11] = [
        (3, l.phdr),  // AT_PHDR
        (4, 56),      // AT_PHENT
        (5, l.phnum), // AT_PHNUM
        (6, 4096),    // AT_PAGESZ
        (9, l.entry), // AT_ENTRY
        (16, 0),      // AT_HWCAP: integer only for now
        (26, 0),      // AT_HWCAP2
        (25, random), // AT_RANDOM
        (15, platform), // AT_PLATFORM
        (23, 0),      // AT_SECURE
        (0, 0),       // AT_NULL
    ];
    let mut words: Vec<u64> = vec![args.len() as u64];
    words.extend(&argp);
    words.push(0);
    words.extend(&envp);
    words.push(0);
    for (k, v) in aux {
        words.push(k);
        words.push(v);
    }
    let sp = (top - words.len() as u64 * 8) & !15;
    for (i, w) in words.iter().enumerate() {
        unsafe { ((sp + i as u64 * 8) as *mut u64).write(*w) };
    }
    sp
}
