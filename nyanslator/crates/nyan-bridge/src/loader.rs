//! Loads ARM64 shared libraries into the process (guest code; never run
//! natively, only translated, so everything is mapped readable and writable).
//!
//! Dependencies: an ARM library found in the namespace's search path (the
//! app's `lib/arm64` directory) is loaded the same way; anything else is an
//! Android system library, used as the x86 library the process already has.
//! Its functions reach ARM code as thunks (see `thunks`), its data objects
//! (`stderr`, `environ`, `__stack_chk_guard`...) by their real address: the
//! LP64 layouts of bionic match on both architectures.

use std::collections::HashMap;
use std::ffi::CStr;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};

use crate::host::HostLib;
use crate::sys;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_TLS: u32 = 7;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_HASH: u64 = 4;
const DT_STRTAB: u64 = 5;
const DT_SYMTAB: u64 = 6;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_INIT: u64 = 12;
const DT_SONAME: u64 = 14;
const DT_JMPREL: u64 = 23;
const DT_INIT_ARRAY: u64 = 25;
const DT_INIT_ARRAYSZ: u64 = 27;
const DT_GNU_HASH: u64 = 0x6fff_fef5;

const R_AARCH64_NONE: u32 = 0;
const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_GLOB_DAT: u32 = 1025;
const R_AARCH64_JUMP_SLOT: u32 = 1026;
const R_AARCH64_RELATIVE: u32 = 1027;

/// A symbol a library defines.
#[derive(Clone, Copy, Debug)]
pub struct Sym {
    pub addr: u64,
    pub is_func: bool,
}

pub struct GuestLib {
    pub path: String,
    pub soname: String,
    /// Start of the mapping.
    pub base: u64,
    /// Load bias: what is added to the file's virtual addresses.
    pub bias: u64,
    pub size: u64,
    pub symbols: HashMap<String, Sym>,
    pub deps: Vec<Dep>,
    /// DT_INIT, then DT_INIT_ARRAY (after relocation).
    pub init_functions: Vec<u64>,
    /// Program headers in memory, for dl_iterate_phdr.
    pub phdr: u64,
    pub phnum: u16,
}

#[derive(Clone)]
pub enum Dep {
    Guest(Arc<GuestLib>),
    Host(Arc<HostLib>),
}

/// Where a namespace looks for ARM libraries.
#[derive(Default, Clone, Debug)]
pub struct SearchPath {
    pub dirs: Vec<String>,
}

static LOADED: Mutex<Vec<Arc<GuestLib>>> = Mutex::new(Vec::new());

/// Every loaded ARM library.
pub fn all() -> Vec<Arc<GuestLib>> {
    LOADED.lock().unwrap().clone()
}

/// `name` in any loaded ARM library (dlsym with RTLD_DEFAULT).
pub fn any_symbol(name: &str) -> Option<u64> {
    LOADED.lock().unwrap().iter().find_map(|l| l.symbols.get(name).map(|s| s.addr))
}

/// The loaded guest library that contains `addr`, if any.
pub fn lib_at(addr: u64) -> Option<Arc<GuestLib>> {
    LOADED.lock().unwrap().iter().find(|l| addr >= l.base && addr < l.base + l.size).cloned()
}

/// Loads `name` (a path or a bare file name) and its dependencies; runs the
/// initializers of what was newly loaded.
pub fn load(name: &str, search: &SearchPath) -> Result<Arc<GuestLib>, String> {
    let mut fresh = Vec::new();
    let lib = load_inner(name, search, &mut fresh)?;
    // Dependencies first: they were pushed first.
    for l in &fresh {
        crate::guest::run_initializers(l);
    }
    Ok(lib)
}

fn find(name: &str, search: &SearchPath) -> Option<String> {
    if name.contains('/') {
        return std::path::Path::new(name).exists().then(|| name.to_owned());
    }
    search.dirs.iter().map(|d| format!("{d}/{name}")).find(|p| std::path::Path::new(p).exists())
}

fn load_inner(name: &str, search: &SearchPath, fresh: &mut Vec<Arc<GuestLib>>) -> Result<Arc<GuestLib>, String> {
    let base_name = name.rsplit('/').next().unwrap_or(name);
    if let Some(l) = LOADED.lock().unwrap().iter().find(|l| l.path == name || l.soname == base_name) {
        return Ok(l.clone());
    }
    let path = find(name, search).ok_or_else(|| format!("{name}: not found"))?;
    let mut image = map_elf(&path)?;
    // Dependencies.
    let mut deps = Vec::new();
    for needed in &image.needed {
        if find(needed, search).is_some() {
            deps.push(Dep::Guest(load_inner(needed, search, fresh)?));
        } else {
            match HostLib::open(needed) {
                Some(h) => deps.push(Dep::Host(h)),
                None => return Err(format!("{path}: needs {needed}, found neither as ARM nor as system library")),
            }
        }
    }
    image.lib.deps = deps;
    relocate(&image.lib, &image.dynamic)?;
    let d = &image.dynamic;
    let mut init = Vec::new();
    if d.init != 0 {
        init.push(d.init);
    }
    for i in 0..d.init_array.1 / 8 {
        let f: u64 = rd(d.init_array.0 + 8 * i);
        if f != 0 && f != u64::MAX {
            init.push(f);
        }
    }
    image.lib.init_functions = init;
    let lib = Arc::new(image.lib);
    LOADED.lock().unwrap().push(lib.clone());
    crate::log::info(&format!("loaded {} at {:#x} ({} KiB)", lib.path, lib.base, lib.size >> 10));
    fresh.push(lib.clone());
    Ok(lib)
}

struct Dynamic {
    strtab: u64,
    symtab: u64,
    nsyms: u64,
    rela: (u64, u64),
    jmprel: (u64, u64),
    init: u64,
    init_array: (u64, u64),
}

struct Image {
    lib: GuestLib,
    needed: Vec<String>,
    dynamic: Dynamic,
}

fn rd<T: Copy>(addr: u64) -> T {
    unsafe { (addr as *const T).read_unaligned() }
}

fn cstr(addr: u64) -> String {
    unsafe { CStr::from_ptr(addr as *const std::ffi::c_char) }.to_string_lossy().into_owned()
}

fn map_elf(path: &str) -> Result<Image, String> {
    let file = File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut head = [0u8; 64];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut head, 0).map_err(|e| format!("{path}: {e}"))?;
    if &head[..4] != b"\x7fELF" || head[4] != 2 || u16::from_le_bytes([head[18], head[19]]) != 183 {
        return Err(format!("{path}: not an ARM64 ELF file"));
    }
    let phoff = u64::from_le_bytes(head[32..40].try_into().unwrap());
    let phnum = u16::from_le_bytes([head[56], head[57]]) as usize;
    let mut ph = vec![0u8; phnum * 56];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut ph, phoff).map_err(|e| format!("{path}: {e}"))?;
    let phdr = |i: usize, off: usize| u64::from_le_bytes(ph[i * 56 + off..i * 56 + off + 8].try_into().unwrap());
    let ptype = |i: usize| u32::from_le_bytes(ph[i * 56..i * 56 + 4].try_into().unwrap());
    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for i in 0..phnum {
        if ptype(i) == PT_LOAD {
            lo = lo.min(phdr(i, 16) & !0xfff);
            hi = hi.max(phdr(i, 16) + phdr(i, 40));
        }
        if ptype(i) == PT_TLS {
            return Err(format!("{path}: thread-local storage is not supported yet"));
        }
    }
    let size = (hi - lo + 0xfff) & !0xfff;
    // The program headers lie in the first loaded segment (file offset 0).
    // Reserve the whole span, then map each segment over it.
    let base = sys::mmap(0, size, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
        .map_err(|e| format!("{path}: reserving {size} bytes: error {e}"))?
        - lo;
    let fd = file.as_raw_fd();
    let mut dyn_addr = 0;
    for i in 0..phnum {
        match ptype(i) {
            PT_LOAD => {
                let (off, vaddr, filesz, memsz) = (phdr(i, 8), phdr(i, 16), phdr(i, 32), phdr(i, 40));
                let page = vaddr & !0xfff;
                let skew = vaddr - page;
                if filesz > 0 {
                    sys::mmap(base + page, filesz + skew, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_FIXED, fd, off - skew)
                        .map_err(|e| format!("{path}: mapping a segment: error {e}"))?;
                }
                // bss: the rest of the last file page is zero, further pages are fresh.
                let file_end = base + vaddr + filesz;
                let mem_end = base + vaddr + memsz;
                if memsz > filesz {
                    let page_end = (file_end + 0xfff) & !0xfff;
                    unsafe { std::ptr::write_bytes(file_end as *mut u8, 0, (page_end.min(mem_end) - file_end) as usize) };
                    if mem_end > page_end {
                        sys::mmap(page_end, mem_end - page_end, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS | sys::MAP_FIXED, -1, 0)
                            .map_err(|e| format!("{path}: bss: error {e}"))?;
                    }
                }
            }
            PT_DYNAMIC => dyn_addr = base + phdr(i, 16),
            _ => {}
        }
    }
    if dyn_addr == 0 {
        return Err(format!("{path}: no dynamic section"));
    }
    let phdr_addr = base + lo + phoff;
    // Dynamic section (addresses relative to base).
    let mut d = Dynamic { strtab: 0, symtab: 0, nsyms: 0, rela: (0, 0), jmprel: (0, 0), init: 0, init_array: (0, 0) };
    let (mut needed_off, mut soname_off, mut hash, mut gnu_hash) = (Vec::new(), None, 0, 0);
    let mut p = dyn_addr;
    loop {
        let (tag, val): (u64, u64) = (rd(p), rd(p + 8));
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed_off.push(val),
            DT_SONAME => soname_off = Some(val),
            DT_STRTAB => d.strtab = base + val,
            DT_SYMTAB => d.symtab = base + val,
            DT_HASH => hash = base + val,
            DT_GNU_HASH => gnu_hash = base + val,
            DT_RELA => d.rela.0 = base + val,
            DT_RELASZ => d.rela.1 = val,
            DT_JMPREL => d.jmprel.0 = base + val,
            DT_PLTRELSZ => d.jmprel.1 = val,
            DT_INIT => d.init = base + val,
            DT_INIT_ARRAY => d.init_array.0 = base + val,
            DT_INIT_ARRAYSZ => d.init_array.1 = val,
            _ => {}
        }
        p += 16;
    }
    d.nsyms = if hash != 0 { rd::<u32>(hash + 4) as u64 } else { gnu_hash_count(gnu_hash) };
    let needed = needed_off.iter().map(|&o| cstr(d.strtab + o)).collect();
    let soname = soname_off.map(|o| cstr(d.strtab + o)).unwrap_or_else(|| path.rsplit('/').next().unwrap().to_owned());
    // Defined symbols.
    let mut symbols = HashMap::new();
    for i in 1..d.nsyms {
        let s = d.symtab + i * 24;
        let (name, info, shndx, value): (u32, u8, u16, u64) = (rd(s), rd(s + 4), rd(s + 6), rd(s + 8));
        if shndx == 0 || name == 0 {
            continue;
        }
        let bind = info >> 4;
        if bind == 0 {
            continue; // local
        }
        let ty = info & 0xf;
        symbols.insert(cstr(d.strtab + name as u64), Sym { addr: base.wrapping_add(value), is_func: ty == 2 });
    }
    let lib = GuestLib {
        path: path.to_owned(),
        soname,
        base: base + lo,
        bias: base,
        size,
        symbols,
        deps: Vec::new(),
        init_functions: Vec::new(),
        phdr: phdr_addr,
        phnum: phnum as u16,
    };
    Ok(Image { lib, needed, dynamic: d })
}

/// Number of symbols from a DT_GNU_HASH table (highest index in a chain + 1).
fn gnu_hash_count(h: u64) -> u64 {
    if h == 0 {
        return 0;
    }
    let (nbuckets, symoffset, bloom_size): (u32, u32, u32) = (rd(h), rd(h + 4), rd(h + 8));
    let buckets = h + 16 + bloom_size as u64 * 8;
    let chains = buckets + nbuckets as u64 * 4;
    let mut max = 0u32;
    for b in 0..nbuckets as u64 {
        max = max.max(rd::<u32>(buckets + b * 4));
    }
    if max < symoffset {
        return symoffset as u64;
    }
    let mut i = max;
    while rd::<u32>(chains + (i - symoffset) as u64 * 4) & 1 == 0 {
        i += 1;
    }
    i as u64 + 1
}

/// Address for symbol `name` as `lib` sees it: its own definition, else its
/// dependencies in breadth-first order (guest definitions, then system
/// libraries through thunks).
pub fn resolve(lib: &GuestLib, name: &str) -> Option<u64> {
    if let Some(s) = lib.symbols.get(name) {
        return Some(s.addr);
    }
    let mut queue: Vec<Dep> = lib.deps.clone();
    let mut i = 0;
    while i < queue.len() {
        match queue[i].clone() {
            Dep::Guest(g) => {
                if let Some(s) = g.symbols.get(name) {
                    return Some(s.addr);
                }
                queue.extend(g.deps.iter().cloned());
            }
            Dep::Host(h) => {
                if let Some(a) = h.guest_address(name) {
                    return Some(a);
                }
            }
        }
        i += 1;
        if i > 4096 {
            break;
        }
    }
    None
}

fn relocate(lib: &GuestLib, d: &Dynamic) -> Result<(), String> {
    let base = lib.bias;
    let mut missing: Vec<String> = Vec::new();
    for (start, size) in [d.rela, d.jmprel] {
        let mut r = start;
        while r < start + size {
            let (offset, info, addend): (u64, u64, i64) = (rd(r), rd(r + 8), rd(r + 16));
            r += 24;
            let (ty, symi) = ((info & 0xffff_ffff) as u32, info >> 32);
            let at = base + offset;
            let mut sym_value = || -> Option<u64> {
                let s = d.symtab + symi * 24;
                let name = cstr(d.strtab + rd::<u32>(s) as u64);
                let shndx: u16 = rd(s + 6);
                if shndx != 0 {
                    return Some(base + rd::<u64>(s + 8));
                }
                if let Some(a) = resolve(lib, &name) {
                    return Some(a);
                }
                if rd::<u8>(s + 4) >> 4 == 2 {
                    return Some(0); // weak: absent is fine
                }
                if !missing.contains(&name) {
                    missing.push(name.clone());
                }
                // A call lands in a thunk that names the symbol.
                Some(crate::thunks::missing(&name))
            };
            let value = match ty {
                R_AARCH64_NONE => continue,
                R_AARCH64_RELATIVE => base.wrapping_add(addend as u64),
                R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT | R_AARCH64_JUMP_SLOT => {
                    sym_value().map_or(0, |v| v.wrapping_add(addend as u64))
                }
                other => return Err(format!("{}: relocation type {other} is not supported yet", lib.path)),
            };
            unsafe { (at as *mut u64).write_unaligned(value) };
        }
    }
    if !missing.is_empty() {
        crate::log::warn(&format!("{}: {} undefined symbols, e.g. {:?}", lib.path, missing.len(), &missing[..missing.len().min(8)]));
    }
    Ok(())
}
