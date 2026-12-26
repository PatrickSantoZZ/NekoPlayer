//! System functions that cannot be called the generic way: they take ARM
//! callbacks, hand out library handles, work on the ARM stack or read an
//! A64 va_list. Everything else goes straight to the x86 function.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Arc, Mutex};

use nyan_core::interp::Cpu;

use crate::format::{self, VaList};
use crate::host::HostLib;
use crate::loader::{self, GuestLib, SearchPath};
use crate::thunks::Special;
use crate::{guest, log};

/// The special handling for system function `name`, if it needs one.
pub fn special(name: &str) -> Option<(Special, u32)> {
    if let Some(f) = crate::gl::special(name) {
        return Some((f, 0));
    }
    let f: Special = match name {
        "dlopen" | "android_dlopen_ext" => dlopen,
        "dlsym" => dlsym,
        "dlclose" => ret_zero,
        "dlerror" => dlerror,
        "dladdr" => dladdr,
        "dl_iterate_phdr" => dl_iterate_phdr,
        "__cxa_atexit" | "atexit" | "__cxa_thread_atexit_impl" => ret_zero,
        "__cxa_finalize" => ret_zero,
        "getauxval" => getauxval,
        "syscall" => syscall,
        "eglGetProcAddress" => egl_get_proc_address,
        "vkGetInstanceProcAddr" => vk_get_instance_proc_addr,
        "vkGetDeviceProcAddr" => vk_get_device_proc_addr,
        "pthread_getattr_np" => pthread_getattr_np,
        "stat" | "stat64" => stat,
        "lstat" | "lstat64" => lstat,
        "fstat" | "fstat64" => fstat,
        "fstatat" | "fstatat64" => fstatat,
        "epoll_ctl" => epoll_ctl,
        "epoll_wait" => epoll_wait,
        "epoll_pwait" => epoll_pwait,
        "pthread_create" => pthread_create,
        "pthread_once" => pthread_once,
        "pthread_key_create" => pthread_key_create,
        "setjmp" | "_setjmp" | "sigsetjmp" => setjmp,
        "longjmp" | "_longjmp" | "siglongjmp" => longjmp,
        "sigaction" | "sigaction64" => crate::signals::sigaction_wrap,
        "signal" | "bsd_signal" => crate::signals::signal_wrap,
        "qsort" => qsort,
        "vsnprintf" => vsnprintf,
        "__vsnprintf_chk" => vsnprintf_chk,
        "vsprintf" => vsprintf,
        "__vsprintf_chk" => vsprintf_chk,
        "vasprintf" => vasprintf,
        "vprintf" => vprintf,
        "vfprintf" => vfprintf,
        "__android_log_vprint" => android_log_vprint,
        "vsscanf" => vsscanf,
        "vfscanf" => vfscanf,
        "bsearch" => bsearch,
        "__system_property_read_callback" => property_read_callback,
        "vswprintf" => unsupported,
        _ => return None,
    };
    Some((f, 0))
}

fn ret_zero(cpu: &mut Cpu, _: u32) {
    cpu.x[0] = 0;
}

fn cstr(p: u64) -> String {
    if p == 0 {
        return String::new();
    }
    unsafe { CStr::from_ptr(p as *const c_char) }.to_string_lossy().into_owned()
}

fn unsupported(cpu: &mut Cpu, _: u32) {
    log::fatal(&format!(
        "unsupported system function {} called from {}",
        crate::thunks::name_at(cpu.pc - 4),
        guest::describe(cpu.x[30])
    ));
}

// ----- dynamic loading -----

enum Handle {
    Guest(Arc<GuestLib>),
    Host(Arc<HostLib>),
}

static HANDLES: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static ERROR: Mutex<Option<CString>> = Mutex::new(None);

/// Directories ARM code's dlopen searches (the app's ARM library directory,
/// learned from the namespaces ART creates).
pub static SEARCH: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn set_error(e: &str) {
    *ERROR.lock().unwrap() = CString::new(e.replace('\0', " ")).ok();
}

fn new_handle(h: Handle) -> u64 {
    let p = Box::into_raw(Box::new(h)) as usize;
    HANDLES.lock().unwrap().push(p);
    p as u64
}

fn handle(p: u64) -> Option<&'static Handle> {
    HANDLES.lock().unwrap().contains(&(p as usize)).then(|| unsafe { &*(p as *const Handle) })
}

fn dlopen(cpu: &mut Cpu, _: u32) {
    let name = cstr(cpu.x[0]);
    if cpu.x[0] == 0 {
        cpu.x[0] = new_handle(Handle::Host(HostLib::open("libc.so").unwrap()));
        return;
    }
    let search = SearchPath { dirs: SEARCH.lock().unwrap().clone() };
    let is_arm = |p: &str| {
        std::fs::read(p).map(|b| b.len() > 19 && &b[..4] == b"\x7fELF" && b[18] == 183).unwrap_or(false)
    };
    let local = if name.contains('/') { Some(name.clone()) } else { search.dirs.iter().map(|d| format!("{d}/{name}")).find(|p| std::path::Path::new(p).exists()) };
    if let Some(p) = local.filter(|p| is_arm(p)) {
        match loader::load(&p, &search) {
            Ok(l) => cpu.x[0] = new_handle(Handle::Guest(l)),
            Err(e) => {
                set_error(&e);
                cpu.x[0] = 0;
            }
        }
        return;
    }
    let base = name.rsplit('/').next().unwrap_or(&name).to_owned();
    match HostLib::open(&base) {
        Some(h) => cpu.x[0] = new_handle(Handle::Host(h)),
        None => {
            set_error(&format!("dlopen failed: library \"{name}\" not found"));
            cpu.x[0] = 0;
        }
    }
}

fn dlsym(cpu: &mut Cpu, _: u32) {
    let name = cstr(cpu.x[1]);
    let found = match handle(cpu.x[0]) {
        Some(Handle::Guest(l)) => loader::resolve(l, &name),
        Some(Handle::Host(h)) => h.guest_address(&name),
        // RTLD_DEFAULT / RTLD_NEXT / unknown: every ARM library, then libc.
        None => loader::any_symbol(&name).or_else(|| HostLib::open("libc.so").and_then(|h| h.guest_address(&name))),
    };
    if found.is_none() {
        set_error(&format!("undefined symbol: {name}"));
    }
    cpu.x[0] = found.unwrap_or(0);
}

fn dlerror(cpu: &mut Cpu, _: u32) {
    // The string stays valid until the next error, like bionic's.
    let e = ERROR.lock().unwrap();
    cpu.x[0] = e.as_ref().map_or(0, |c| c.as_ptr() as u64);
}

/// dladdr(addr, Dl_info*) for ARM addresses; others go to bionic.
fn dladdr(cpu: &mut Cpu, _: u32) {
    let (addr, info) = (cpu.x[0], cpu.x[1]);
    match loader::lib_at(addr) {
        Some(l) => {
            let name = CString::new(l.path.clone()).unwrap().into_raw() as u64; // kept for the process
            let (sname, saddr) = l
                .symbols
                .iter()
                .filter(|(_, s)| s.addr <= addr)
                .max_by_key(|(_, s)| s.addr)
                .map(|(n, s)| (CString::new(n.as_str()).unwrap().into_raw() as u64, s.addr))
                .unwrap_or((0, 0));
            unsafe {
                *(info as *mut [u64; 4]) = [name, l.base, sname, saddr];
            }
            cpu.x[0] = 1;
        }
        None => cpu.x[0] = 0,
    }
}

/// dl_iterate_phdr over the ARM libraries (C++ exceptions find their
/// unwind tables this way).
fn dl_iterate_phdr(cpu: &mut Cpu, _: u32) {
    let (cb, data) = (cpu.x[0], cpu.x[1]);
    for l in loader::all() {
        let name = CString::new(l.path.clone()).unwrap();
        // struct dl_phdr_info: addr, name, phdr, phnum (+ unused counters)
        let mut info = [0u64; 8];
        info[0] = l.bias;
        info[1] = name.as_ptr() as u64;
        info[2] = l.phdr;
        info[3] = l.phnum as u64;
        let r = guest::call(cb, &[info.as_ptr() as u64, 64, data], &[], &[]);
        if r.x0 as c_int != 0 {
            cpu.x[0] = r.x0;
            return;
        }
    }
    cpu.x[0] = 0;
}

fn getauxval(cpu: &mut Cpu, _: u32) {
    const AT_HWCAP: u64 = 16;
    const AT_HWCAP2: u64 = 26;
    unsafe extern "C" {
        fn getauxval(t: u64) -> u64;
    }
    cpu.x[0] = match cpu.x[0] {
        AT_HWCAP => 0b11, // FP, ASIMD
        AT_HWCAP2 => 0,
        t => unsafe { getauxval(t) },
    };
}

/// syscall(): the number is ARM64's; goes the same way as `svc #0`, with
/// libc's convention for errors (-1 and errno).
fn syscall(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn __errno() -> *mut c_int;
    }
    let saved: ([u64; 7], u64) = (cpu.x[0..7].try_into().unwrap(), cpu.x[8]);
    cpu.x[8] = cpu.x[0];
    for i in 0..6 {
        cpu.x[i] = cpu.x[i + 1];
    }
    crate::syscall::handle(cpu);
    let ret = cpu.x[0] as i64;
    cpu.x[1..7].copy_from_slice(&saved.0[1..7]);
    cpu.x[8] = saved.1;
    cpu.x[0] = if (-4095..0).contains(&ret) {
        unsafe { *__errno() = -ret as c_int };
        u64::MAX
    } else {
        ret as u64
    };
}

// ----- structures laid out differently on x86-64 -----

fn errno_result(cpu: &mut Cpu, r: i64) {
    unsafe extern "C" {
        fn __errno() -> *mut c_int;
    }
    cpu.x[0] = if r < 0 {
        unsafe { *__errno() = -r as c_int };
        u64::MAX
    } else {
        r as u64
    };
}

const AT_FDCWD: u64 = -100i64 as u64;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;

/// struct stat: 128 bytes on ARM64, 144 on x86-64.
fn stat(cpu: &mut Cpu, _: u32) {
    let r = crate::syscall::stat_call(262, AT_FDCWD, cpu.x[0], cpu.x[1], 0);
    errno_result(cpu, r);
}

fn lstat(cpu: &mut Cpu, _: u32) {
    let r = crate::syscall::stat_call(262, AT_FDCWD, cpu.x[0], cpu.x[1], AT_SYMLINK_NOFOLLOW);
    errno_result(cpu, r);
}

fn fstat(cpu: &mut Cpu, _: u32) {
    let r = crate::syscall::stat_call(5, cpu.x[0], 0, cpu.x[1], 0);
    errno_result(cpu, r);
}

fn fstatat(cpu: &mut Cpu, _: u32) {
    let r = crate::syscall::stat_call(262, cpu.x[0] as i32 as i64 as u64, cpu.x[1], cpu.x[2], cpu.x[3]);
    errno_result(cpu, r);
}

/// struct epoll_event: {u32 events; u64 data} is 16 bytes on ARM64 and
/// packed into 12 on x86-64.
fn epoll_ctl(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn epoll_ctl(epfd: c_int, op: c_int, fd: c_int, ev: *mut u8) -> c_int;
    }
    let ev = cpu.x[3];
    let mut packed = [0u8; 12];
    let p = if ev == 0 {
        std::ptr::null_mut()
    } else {
        unsafe {
            packed[..4].copy_from_slice(&(ev as *const u32).read_unaligned().to_le_bytes());
            packed[4..].copy_from_slice(&((ev + 8) as *const u64).read_unaligned().to_le_bytes());
        }
        packed.as_mut_ptr()
    };
    cpu.x[0] = unsafe { epoll_ctl(cpu.x[0] as c_int, cpu.x[1] as c_int, cpu.x[2] as c_int, p) } as i64 as u64;
}

fn epoll_wait_common(cpu: &mut Cpu, sigmask: u64) {
    unsafe extern "C" {
        fn epoll_pwait(epfd: c_int, ev: *mut u8, max: c_int, timeout: c_int, mask: u64) -> c_int;
    }
    let (out, max) = (cpu.x[1], cpu.x[2] as c_int);
    let mut buf = vec![0u8; 12 * max.max(0) as usize];
    let n = unsafe { epoll_pwait(cpu.x[0] as c_int, buf.as_mut_ptr(), max, cpu.x[3] as c_int, sigmask) };
    for i in 0..n.max(0) as usize {
        let e = &buf[12 * i..12 * i + 12];
        unsafe {
            ((out + 16 * i as u64) as *mut u32).write_unaligned(u32::from_le_bytes(e[..4].try_into().unwrap()));
            ((out + 16 * i as u64 + 8) as *mut u64).write_unaligned(u64::from_le_bytes(e[4..].try_into().unwrap()));
        }
    }
    cpu.x[0] = n as i64 as u64;
}

fn epoll_wait(cpu: &mut Cpu, _: u32) {
    epoll_wait_common(cpu, 0);
}

fn epoll_pwait(cpu: &mut Cpu, _: u32) {
    epoll_wait_common(cpu, cpu.x[4]);
}

// ----- function pointers handed out by x86 libraries -----

/// The x86 function `name` in `lib`, looked up once.
fn host_symbol(lib: &CStr, name: &CStr) -> u64 {
    unsafe extern "C" {
        fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let h = unsafe { dlopen(lib.as_ptr(), 2) }; // RTLD_NOW
    if h.is_null() {
        return 0;
    }
    unsafe { dlsym(h, name.as_ptr()) as u64 }
}

/// Calls the x86 getter `getter(args...)` and gives ARM code a thunk for
/// the x86 function pointer it returns.
fn proc_address(cpu: &mut Cpu, lib: &CStr, getter: &CStr, nargs: usize) {
    let f = host_symbol(lib, getter);
    if f == 0 {
        cpu.x[0] = 0;
        return;
    }
    let mut x = [0u64; 8];
    x[..nargs].copy_from_slice(&cpu.x[..nargs]);
    let r = unsafe { crate::abi::call_host(f, &x, &[0; 8], 0, 0) }.rax;
    cpu.x[0] = if r == 0 { 0 } else { crate::thunks::host_function(r, crate::thunks::Conv::Generic) };
}

fn egl_get_proc_address(cpu: &mut Cpu, _: u32) {
    if cpu.x[0] != 0 {
        let name = unsafe { CStr::from_ptr(cpu.x[0] as *const c_char) };
        if let Some(t) = crate::gl::proc_thunk(name) {
            cpu.x[0] = t;
            return;
        }
    }
    proc_address(cpu, c"libEGL.so", c"eglGetProcAddress", 1);
}

fn vk_get_instance_proc_addr(cpu: &mut Cpu, _: u32) {
    proc_address(cpu, c"libvulkan.so", c"vkGetInstanceProcAddr", 2);
}

fn vk_get_device_proc_addr(cpu: &mut Cpu, _: u32) {
    proc_address(cpu, c"libvulkan.so", c"vkGetDeviceProcAddr", 2);
}

// ----- threads -----

/// pthread_getattr_np: the stack ARM code runs on is the guest stack (a
/// garbage collector scans what lies between sp and the stack's end).
fn pthread_getattr_np(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn pthread_getattr_np(t: u64, attr: u64) -> c_int;
    }
    let (thread, attr) = (cpu.x[0], cpu.x[1]);
    let r = unsafe { pthread_getattr_np(thread, attr) };
    if r == 0 {
        // pthread_attr_t (64-bit bionic): flags, stack_base, stack_size, guard_size, ...
        if let Some((base, size)) = guest::stack_of(thread) {
            unsafe {
                ((attr + 8) as *mut u64).write(base);
                ((attr + 16) as *mut u64).write(size);
            }
        }
    }
    cpu.x[0] = r as u64;
}

struct Start {
    f: u64,
    arg: u64,
}

extern "C" fn thread_main(p: *mut c_void) -> *mut c_void {
    let s = unsafe { Box::from_raw(p as *mut Start) };
    guest::call(s.f, &[s.arg], &[], &[]).x0 as *mut c_void
}

fn pthread_create(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn pthread_create(t: *mut u64, attr: *const c_void, f: extern "C" fn(*mut c_void) -> *mut c_void, arg: *mut c_void) -> c_int;
    }
    let start = Box::into_raw(Box::new(Start { f: cpu.x[2], arg: cpu.x[3] }));
    cpu.x[0] = unsafe { pthread_create(cpu.x[0] as *mut u64, cpu.x[1] as *const c_void, thread_main, start as *mut c_void) } as u64;
}

/// pthread_once with an ARM init function (bionic's pthread_once_t is an int).
fn pthread_once(cpu: &mut Cpu, _: u32) {
    use std::sync::atomic::{AtomicI32, Ordering};
    let once = unsafe { &*(cpu.x[0] as *const AtomicI32) };
    let init = cpu.x[1];
    if once.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        guest::call(init, &[], &[], &[]);
        once.store(2, Ordering::Release);
    } else {
        while once.load(Ordering::Acquire) != 2 {
            std::thread::yield_now();
        }
    }
    cpu.x[0] = 0;
}

/// pthread_key_create: an ARM destructor is dropped (it would run on an x86
/// thread exit without a guest context).
fn pthread_key_create(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn pthread_key_create(key: *mut u32, d: *const c_void) -> c_int;
    }
    cpu.x[0] = unsafe { pthread_key_create(cpu.x[0] as *mut u32, std::ptr::null()) } as u64;
}

// ----- setjmp / longjmp on the ARM state -----

/// Saves x19..x30, sp and d8..d15 into the jmp_buf.
fn setjmp(cpu: &mut Cpu, _: u32) {
    let buf = cpu.x[0] as *mut u64;
    unsafe {
        for i in 0..12 {
            *buf.add(i) = cpu.x[19 + i];
        }
        *buf.add(12) = cpu.sp;
        for i in 0..8 {
            *buf.add(13 + i) = cpu.v[8 + i][0];
        }
    }
    cpu.x[0] = 0;
}

/// Restores what setjmp saved; the thunk's `ret` then returns from setjmp
/// a second time, with `val` (or 1).
fn longjmp(cpu: &mut Cpu, _: u32) {
    let buf = cpu.x[0] as *const u64;
    let val = cpu.x[1] as u32;
    unsafe {
        for i in 0..12 {
            cpu.x[19 + i] = *buf.add(i);
        }
        cpu.sp = *buf.add(12);
        for i in 0..8 {
            cpu.v[8 + i] = [*buf.add(13 + i), 0];
        }
    }
    cpu.x[0] = if val == 0 { 1 } else { val as u64 };
}

/// qsort with an ARM comparator.
fn qsort(cpu: &mut Cpu, _: u32) {
    let (base, n, size, cmp) = (cpu.x[0], cpu.x[1] as usize, cpu.x[2] as usize, cpu.x[3]);
    let data = unsafe { std::slice::from_raw_parts_mut(base as *mut u8, n * size) };
    let mut items: Vec<Vec<u8>> = data.chunks(size).map(|c| c.to_vec()).collect();
    items.sort_by(|a, b| {
        let r = guest::call(cmp, &[a.as_ptr() as u64, b.as_ptr() as u64], &[], &[]).x0 as i32;
        r.cmp(&0)
    });
    for (i, it) in items.iter().enumerate() {
        data[i * size..(i + 1) * size].copy_from_slice(it);
    }
}

fn bsearch(cpu: &mut Cpu, _: u32) {
    let (key, base, n, size, cmp) = (cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3], cpu.x[4]);
    let (mut lo, mut hi) = (0u64, n);
    cpu.x[0] = 0;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let elem = base + mid * size;
        let r = guest::call(cmp, &[key, elem], &[], &[]).x0 as i32;
        match r.cmp(&0) {
            std::cmp::Ordering::Equal => {
                cpu.x[0] = elem;
                return;
            }
            std::cmp::Ordering::Less => hi = mid,
            std::cmp::Ordering::Greater => lo = mid + 1,
        }
    }
}

/// __system_property_read_callback(pi, callback(cookie, name, value, serial), cookie)
fn property_read_callback(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn __system_property_read_callback(pi: u64, cb: extern "C" fn(u64, u64, u64, u32), cookie: u64);
    }
    extern "C" fn relay(cookie: u64, name: u64, value: u64, serial: u32) {
        let (f, c) = unsafe { *(cookie as *const (u64, u64)) };
        guest::call(f, &[c, name, value, serial as u64], &[], &[]);
    }
    let pair = (cpu.x[1], cpu.x[2]);
    unsafe { __system_property_read_callback(cpu.x[0], relay, &pair as *const (u64, u64) as u64) };
}

// ----- scanf family with an A64 va_list -----

/// Number of pointer arguments a scanf format consumes.
fn scanf_args(fmt: u64) -> usize {
    let f = unsafe { CStr::from_ptr(fmt as *const c_char) }.to_bytes();
    let (mut i, mut n) = (0, 0);
    while i < f.len() {
        if f[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i < f.len() && f[i] == b'%' {
            i += 1;
            continue;
        }
        let suppressed = i < f.len() && f[i] == b'*';
        if suppressed {
            i += 1;
        }
        while i < f.len() && (f[i].is_ascii_digit() || b"hljztLqm".contains(&f[i])) {
            i += 1;
        }
        if i < f.len() && f[i] == b'[' {
            i += 1;
            if i < f.len() && f[i] == b'^' {
                i += 1;
            }
            if i < f.len() && f[i] == b']' {
                i += 1;
            }
            while i < f.len() && f[i] != b']' {
                i += 1;
            }
        }
        i += 1;
        if !suppressed {
            n += 1;
        }
    }
    n
}

/// Calls the x86 scanf-style function `f(first, fmt, ...)` with the pointers
/// in the A64 va_list.
fn scanf_call(cpu: &mut Cpu, f: u64, first: u64, fmt: u64, va: u64) {
    let n = scanf_args(fmt).min(22);
    let mut list = VaList(va);
    let ptrs: Vec<u64> = (0..n).map(|_| format::Args::int(&mut list)).collect();
    let mut x = [0u64; 8];
    x[0] = first;
    x[1] = fmt;
    for (i, &p) in ptrs.iter().take(6).enumerate() {
        x[2 + i] = p;
    }
    let extra: Vec<u64> = ptrs.iter().skip(6).copied().collect();
    let r = unsafe { crate::abi::call_host(f, &x, &[0; 8], extra.as_ptr() as u64, extra.len()) };
    cpu.x[0] = r.rax as i32 as i64 as u64;
}

fn vsscanf(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn sscanf(s: *const c_char, fmt: *const c_char, ...) -> c_int;
    }
    let (s, fmt, va) = (cpu.x[0], cpu.x[1], cpu.x[2]);
    scanf_call(cpu, sscanf as *const () as u64, s, fmt, va);
}

fn vfscanf(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn fscanf(f: *mut c_void, fmt: *const c_char, ...) -> c_int;
    }
    let (file, fmt, va) = (cpu.x[0], cpu.x[1], cpu.x[2]);
    scanf_call(cpu, fscanf as *const () as u64, file, fmt, va);
}

// ----- printf family with an A64 va_list -----

fn write_c(buf: u64, size: usize, text: &[u8]) {
    if size == 0 || buf == 0 {
        return;
    }
    let n = text.len().min(size - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buf as *mut u8, n);
        *((buf + n as u64) as *mut u8) = 0;
    }
}

fn vsnprintf(cpu: &mut Cpu, _: u32) {
    let text = format::format(cpu.x[2], &mut VaList(cpu.x[3]));
    write_c(cpu.x[0], cpu.x[1] as usize, &text);
    cpu.x[0] = text.len() as u64;
}

fn vsnprintf_chk(cpu: &mut Cpu, _: u32) {
    // (buf, maxlen, flags, slen, fmt, va)
    let text = format::format(cpu.x[4], &mut VaList(cpu.x[5]));
    write_c(cpu.x[0], cpu.x[1] as usize, &text);
    cpu.x[0] = text.len() as u64;
}

/// __vsprintf_chk(buf, flags, buf_size, fmt, va): like bionic, a result
/// that does not fit the buffer the compiler knew of is fatal.
fn vsprintf_chk(cpu: &mut Cpu, _: u32) {
    let text = format::format(cpu.x[3], &mut VaList(cpu.x[4]));
    let size = cpu.x[2] as usize;
    if text.len() >= size {
        log::fatal(&format!("__vsprintf_chk: {} bytes into a {size}-byte buffer", text.len() + 1));
    }
    write_c(cpu.x[0], usize::MAX, &text);
    cpu.x[0] = text.len() as u64;
}

fn vsprintf(cpu: &mut Cpu, _: u32) {
    let text = format::format(cpu.x[1], &mut VaList(cpu.x[2]));
    write_c(cpu.x[0], usize::MAX, &text);
    cpu.x[0] = text.len() as u64;
}

fn vasprintf(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn malloc(n: usize) -> *mut u8;
    }
    let text = format::format(cpu.x[1], &mut VaList(cpu.x[2]));
    let p = unsafe { malloc(text.len() + 1) } as u64;
    write_c(p, text.len() + 1, &text);
    unsafe { *(cpu.x[0] as *mut u64) = p };
    cpu.x[0] = text.len() as u64;
}

fn vprintf(cpu: &mut Cpu, _: u32) {
    use std::io::Write;
    let text = format::format(cpu.x[0], &mut VaList(cpu.x[1]));
    let _ = std::io::stdout().write_all(&text);
    cpu.x[0] = text.len() as u64;
}

fn vfprintf(cpu: &mut Cpu, _: u32) {
    unsafe extern "C" {
        fn fwrite(p: *const u8, size: usize, n: usize, f: *mut c_void) -> usize;
    }
    let text = format::format(cpu.x[1], &mut VaList(cpu.x[2]));
    unsafe { fwrite(text.as_ptr(), 1, text.len(), cpu.x[0] as *mut c_void) };
    cpu.x[0] = text.len() as u64;
}

fn android_log_vprint(cpu: &mut Cpu, _: u32) {
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    let text = format::format(cpu.x[2], &mut VaList(cpu.x[3]));
    let c = CString::new(text.into_iter().filter(|&b| b != 0).collect::<Vec<u8>>()).unwrap();
    cpu.x[0] = unsafe { __android_log_write(cpu.x[0] as c_int, cpu.x[1] as *const c_char, c.as_ptr()) } as u64;
}

