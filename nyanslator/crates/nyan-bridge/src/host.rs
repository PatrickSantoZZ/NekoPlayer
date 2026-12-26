//! Android's own (x86) libraries as ARM code sees them.
//!
//! Functions become thunks (`thunks`); data objects are handed out by their
//! real address. Which symbol is which comes from the library's dynamic
//! symbol table in memory (found with dl_iterate_phdr).

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_int, c_void};
use std::sync::{Arc, Mutex};

use crate::sys;

pub struct HostLib {
    pub name: String,
    handle: usize,
    cache: Mutex<HashMap<String, Option<u64>>>,
}

/// Data-object names of each x86 library (by path) asked about so far.
static OBJECTS: Mutex<Vec<(String, Arc<HashSet<String>>)>> = Mutex::new(Vec::new());

/// Whether the symbol `name` found at `addr` is a data object. dlsym with a
/// library's handle also finds symbols of the libraries it depends on
/// (stdio's __sF through libandroid.so), so the library that defines it is
/// the one to ask.
fn is_object(name: &str, addr: u64) -> bool {
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: u64,
        sname: *const std::ffi::c_char,
        saddr: u64,
    }
    unsafe extern "C" {
        fn dladdr(addr: u64, info: *mut DlInfo) -> c_int;
    }
    let mut info = DlInfo { fname: std::ptr::null(), fbase: 0, sname: std::ptr::null(), saddr: 0 };
    if unsafe { dladdr(addr, &mut info) } == 0 || info.fname.is_null() {
        return false;
    }
    let path = unsafe { CStr::from_ptr(info.fname) }.to_string_lossy().into_owned();
    let set = {
        let mut all = OBJECTS.lock().unwrap();
        match all.iter().find(|(p, _)| *p == path) {
            Some((_, s)) => s.clone(),
            None => {
                let s = Arc::new(objects_of(&path));
                all.push((path, s.clone()));
                s
            }
        }
    };
    set.contains(name)
}

static OPEN: Mutex<Vec<Arc<HostLib>>> = Mutex::new(Vec::new());

impl HostLib {
    pub fn open(name: &str) -> Option<Arc<HostLib>> {
        if let Some(h) = OPEN.lock().unwrap().iter().find(|h| h.name == name) {
            return Some(h.clone());
        }
        let c = CString::new(name).ok()?;
        let handle = unsafe { sys::dlopen(c.as_ptr(), sys::RTLD_NOW) };
        if handle.is_null() {
            return None;
        }
        let lib = Arc::new(HostLib { name: name.to_owned(), handle: handle as usize, cache: Mutex::new(HashMap::new()) });
        OPEN.lock().unwrap().push(lib.clone());
        Some(lib)
    }

    /// The address ARM code uses for `name`: a thunk for a function, the
    /// object itself for data. Special functions (dlopen, pthread_create...)
    /// get their own handling (see `wrap`).
    pub fn guest_address(&self, name: &str) -> Option<u64> {
        if let Some(&r) = self.cache.lock().unwrap().get(name) {
            return r;
        }
        let r = self.lookup(name);
        self.cache.lock().unwrap().insert(name.to_owned(), r);
        r
    }

    fn lookup(&self, name: &str) -> Option<u64> {
        let c = CString::new(name).ok()?;
        let addr = unsafe { sys::dlsym(self.handle as *mut c_void, c.as_ptr()) } as u64;
        if addr == 0 {
            return None;
        }
        if is_object(name, addr) {
            return Some(addr);
        }
        if let Some((special, tag)) = crate::wrap::special(name) {
            return Some(crate::thunks::special(name, special, tag));
        }
        Some(crate::thunks::host_function(addr, crate::thunks::Conv::Generic))
    }
}

/// Data-object symbols of a loaded x86 library, from its dynamic section.
fn objects_of(name: &str) -> HashSet<String> {
    struct Search<'a> {
        name: &'a str,
        out: HashSet<String>,
    }
    unsafe extern "C" fn each(info: *mut sys::DlPhdrInfo, _: usize, data: *mut c_void) -> c_int {
        let s = unsafe { &mut *(data as *mut Search) };
        let info = unsafe { &*info };
        if info.name.is_null() {
            return 0;
        }
        let path = unsafe { CStr::from_ptr(info.name) }.to_string_lossy();
        if !(path.ends_with(&format!("/{}", s.name)) || path == s.name) {
            return 0;
        }
        let rd = |a: u64| unsafe { (a as *const u64).read_unaligned() };
        for i in 0..info.phnum as u64 {
            let ph = info.phdr as u64 + i * 56;
            if unsafe { (ph as *const u32).read() } != 2 {
                continue; // PT_DYNAMIC
            }
            let mut d = info.addr + rd(ph + 16);
            let (mut strtab, mut symtab, mut gnu_hash, mut hash) = (0, 0, 0, 0);
            loop {
                let (tag, val) = (rd(d), rd(d + 8));
                match tag {
                    0 => break,
                    5 => strtab = val,
                    6 => symtab = val,
                    4 => hash = val,
                    0x6fff_fef5 => gnu_hash = val,
                    _ => {}
                }
                d += 16;
            }
            // bionic relocates d_ptr entries in memory; accept both forms.
            let fix = |v: u64| if v < info.addr { info.addr + v } else { v };
            let (strtab, symtab) = (fix(strtab), fix(symtab));
            let count = if hash != 0 { (unsafe { ((fix(hash) + 4) as *const u32).read() }) as u64 } else { gnu_count(fix(gnu_hash)) };
            for k in 1..count {
                let sym = symtab + k * 24;
                let (st_name, info_b, shndx) =
                    unsafe { ((sym as *const u32).read(), ((sym + 4) as *const u8).read(), ((sym + 6) as *const u16).read()) };
                if shndx != 0 && info_b & 0xf == 1 {
                    let n = unsafe { CStr::from_ptr((strtab + st_name as u64) as *const std::ffi::c_char) };
                    s.out.insert(n.to_string_lossy().into_owned());
                }
            }
        }
        1
    }
    let mut s = Search { name, out: HashSet::new() };
    unsafe { sys::dl_iterate_phdr(each, &mut s as *mut Search as *mut c_void) };
    s.out
}

fn gnu_count(h: u64) -> u64 {
    if h == 0 {
        return 0;
    }
    let rd32 = |a: u64| unsafe { (a as *const u32).read() };
    let (nbuckets, symoffset, bloom) = (rd32(h), rd32(h + 4), rd32(h + 8));
    let buckets = h + 16 + bloom as u64 * 8;
    let chains = buckets + nbuckets as u64 * 4;
    let max = (0..nbuckets as u64).map(|b| rd32(buckets + b * 4)).max().unwrap_or(0);
    if max < symoffset {
        return symoffset as u64;
    }
    let mut i = max;
    while rd32(chains + (i - symoffset) as u64 * 4) & 1 == 0 {
        i += 1;
    }
    i as u64 + 1
}
