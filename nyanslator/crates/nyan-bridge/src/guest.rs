//! Running ARM code on the current thread.
//!
//! Every x86 thread that calls into ARM code gets its own guest context:
//! CPU state, an ARM stack, a TLS area for TPIDR_EL0 and its own translator
//! (lookup table and statistics) over the process's one cache of translated
//! code, so each region is translated once, not once per thread. Calls nest: ARM code calls an x86 function, which calls back
//! into ARM code (JNI does this all the time); each call saves the CPU state
//! and runs below the caller's frames on the same ARM stack.

use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

use nyan_core::interp::{Cpu, Stop};
use nyan_core::jit::{Cache, Jit};

use crate::loader::GuestLib;
use crate::{log, sys, thunks};

const STACK_SIZE: u64 = 8 << 20;
/// Translated code of all threads together.
const CACHE_SIZE: usize = 1 << 30;
/// Per-thread caches (developer switch debug.nyanslator.shared=0).
const JIT_SIZE: usize = 128 << 20;

static CACHE: OnceLock<Arc<Cache>> = OnceLock::new();

pub struct Guest {
    pub cpu: Cpu,
    jit: Jit,
    stack_top: u64,
    depth: u32,
    /// Address of the thunk whose x86 function runs right now (0: none).
    in_host: AtomicU64,
    tid: i32,
    /// pthread_self() of the thread.
    pthread: u64,
    /// The thread's start time (field 22 of its /proc stat), to tell it from
    /// a later thread that got the same id.
    started: u64,
    /// Translators for signal handlers, one per nesting level: a signal may
    /// arrive while `jit` is in the middle of translating.
    sigjits: Vec<Box<Jit>>,
    sig_depth: usize,
    /// Profiler slot of the thread (see `prof`).
    prof_id: u8,
}

/// Profiler slots: thread id of each (slot = index, wraps at 256).
static PROF_THREADS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

const SIGJIT_SIZE: usize = 32 << 20;

/// Lookup table entries of a thread's main translator: 256K (8 MiB, only
/// the touched pages cost memory). With 64K, hot targets of Azur Lane's
/// main thread evicted each other ~50,000 times a second.
const MAIN_SLOTS: usize = 1 << 18;

/// A thread's main translator: over the shared cache.
fn main_jit() -> Jit {
    let mut j = if std::env::var_os("NYAN_PRIVATE_CACHE").is_some() {
        Jit::with_sizes(JIT_SIZE, MAIN_SLOTS)
    } else {
        Jit::shared(CACHE.get_or_init(|| Cache::new(CACHE_SIZE, MAIN_SLOTS)))
    };
    j.foreign = Some(is_host_code);
    j
}

/// A translator for signal handlers: its own small cache, since a signal may
/// arrive while this thread holds the shared cache's lock.
fn signal_jit() -> Jit {
    let mut j = Jit::with_sizes(SIGJIT_SIZE, 1 << 12);
    j.foreign = Some(is_host_code);
    j
}

/// Every guest context (they live as long as the process), for the watchdog.
static ALL: Mutex<Vec<usize>> = Mutex::new(Vec::new());

thread_local! {
    static GUEST: Cell<*mut Guest> = const { Cell::new(std::ptr::null_mut()) };
    /// Frees the context when the thread ends (its destructor).
    static OWNER: Owner = const { Owner };
}

struct Owner;

impl Drop for Owner {
    fn drop(&mut self) {
        let p = GUEST.with(|g| g.replace(std::ptr::null_mut()));
        if p.is_null() {
            return;
        }
        // A new thread may get the same pthread_t: the context must go, or
        // pthread_getattr_np would report this thread's stack for it.
        ALL.lock().unwrap().retain(|&q| q != p as usize);
        FREED_AT_EXIT.fetch_add(1, Ordering::Relaxed);
        unsafe { free_guest(p) };
    }
}

/// Contexts freed by their thread's destructor, and by the reaper.
static FREED_AT_EXIT: AtomicU64 = AtomicU64::new(0);
static REAPED: AtomicU64 = AtomicU64::new(0);

/// Frees a context no thread uses any more (already out of ALL).
unsafe fn free_guest(p: *mut Guest) {
    let g = unsafe { Box::from_raw(p) };
    // The stack's pages go back to the system but the range stays mapped
    // (reads give zeros): a garbage collector may still scan it until the
    // thread's ARM code unregistered from it. TLS stays as it is.
    unsafe extern "C" {
        fn madvise(addr: u64, len: u64, advice: i32) -> i32;
    }
    unsafe { madvise(g.stack_top - STACK_SIZE, STACK_SIZE, 4) }; // MADV_DONTNEED
    drop(g); // the translators and their code memory
}

/// Start time of thread `tid` of this process: Ok(None) if the thread is
/// gone, Err if that cannot be told right now (then it counts as alive).
fn thread_start(tid: i32) -> Result<Option<u64>, ()> {
    match std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")) {
        Ok(stat) => {
            // Fields after the ") " that ends the name; start time is field 22.
            let t = stat.rsplit_once(") ").and_then(|(_, rest)| rest.split(' ').nth(19)).and_then(|v| v.parse().ok());
            t.map(|t| Some(t)).ok_or(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

fn start_time(tid: i32) -> Option<u64> {
    thread_start(tid).ok().flatten()
}

/// Frees the contexts of threads that ended without their destructor
/// running (threads can end in ways that skip it; their translations would
/// stay forever).
fn reap() {
    let dead: Vec<usize> = {
        let mut all = ALL.lock().unwrap();
        let (dead, alive): (Vec<usize>, Vec<usize>) = all.iter().partition(|&&p| {
            let g = unsafe { &*(p as *const Guest) };
            match thread_start(g.tid) {
                Ok(None) => true,                                  // gone
                Ok(Some(t)) => g.started != 0 && t != g.started, // id reused by a new thread
                Err(()) => false,                                  // cannot tell: keep
            }
        });
        *all = alive;
        dead
    };
    for p in &dead {
        unsafe { free_guest(*p as *mut Guest) };
    }
    REAPED.fetch_add(dead.len() as u64, Ordering::Relaxed);
}

/// This thread's guest context (made on first use, kept for the thread's life).
pub fn current() -> *mut Guest {
    GUEST.with(|g| {
        if g.get().is_null() {
            let stack = sys::mmap(0, STACK_SIZE, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
                .unwrap_or_else(|e| log::fatal(&format!("guest stack: mmap error {e}")));
            let tls = sys::mmap(0, 4096, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
                .unwrap_or_else(|e| log::fatal(&format!("guest TLS: mmap error {e}")));
            let mut cpu = Cpu::default();
            cpu.tpidr = tls;
            unsafe extern "C" {
                fn gettid() -> i32;
                fn pthread_self() -> u64;
            }
            let guest = Box::new(Guest {
                cpu,
                jit: main_jit(),
                stack_top: stack + STACK_SIZE,
                depth: 0,
                in_host: AtomicU64::new(0),
                tid: unsafe { gettid() },
                pthread: unsafe { pthread_self() },
                started: start_time(unsafe { gettid() }).unwrap_or(0),
                sigjits: Vec::new(),
                sig_depth: 0,
                prof_id: {
                    let mut t = PROF_THREADS.lock().unwrap();
                    t.push(unsafe { gettid() });
                    (t.len() - 1) as u8
                },
            });
            let p = Box::into_raw(guest);
            ALL.lock().unwrap().push(p as usize);
            g.set(p);
            // Registers the destructor; fails harmlessly while the thread's
            // destructors already run (pthread key destructors calling ARM code).
            let _ = OWNER.try_with(|_| {});
            crate::prof::start_thread();
        }
        g.get()
    })
}

/// Result of an ARM function: x0, x1 and the low 64 bits of v0.
#[derive(Clone, Copy, Default, Debug)]
pub struct Ret {
    pub x0: u64,
    pub x1: u64,
    pub v0: u64,
}

/// Calls the ARM function at `f` with integer arguments `ints` (x0..x7),
/// floating-point arguments `floats` (v0..v7, raw bits) and `stack` words.
pub fn call(f: u64, ints: &[u64], floats: &[u64], stack: &[u64]) -> Ret {
    let g = current();
    // SAFETY: the context belongs to this thread; nested calls only happen
    // while the outer one is not inside the translator (during a host call).
    let guest = unsafe { &mut *g };
    let saved = guest.cpu.clone();
    // 256 bytes above the outermost frame stay unused: host calls copy up
    // to eight stack words from the guest's sp without knowing its top.
    let mut sp = if guest.depth == 0 { guest.stack_top - 256 } else { (saved.sp - 256) & !15 };
    sp = (sp - 8 * stack.len() as u64) & !15;
    for (i, w) in stack.iter().enumerate() {
        unsafe { ((sp + 8 * i as u64) as *mut u64).write(*w) };
    }
    let cpu = &mut guest.cpu;
    cpu.x[..ints.len().min(8)].copy_from_slice(&ints[..ints.len().min(8)]);
    for (i, &f) in floats.iter().take(8).enumerate() {
        cpu.v[i] = [f, 0];
    }
    cpu.sp = sp;
    cpu.x[30] = thunks::exit_address();
    cpu.pc = f;
    guest.depth += 1;
    // Inside an ARM signal handler: that level's translator (this thread
    // may hold the shared cache's lock in the code the signal interrupted).
    let jit: *mut Jit = match guest.sig_depth {
        0 => &raw mut guest.jit,
        n => &raw mut *guest.sigjits[n - 1],
    };
    run_loop(g, jit, f);
    let guest = unsafe { &mut *g };
    guest.depth -= 1;
    let ret = Ret { x0: guest.cpu.x[0], x1: guest.cpu.x[1], v0: guest.cpu.v[0][0] };
    guest.cpu = saved;
    ret
}

/// One profiler sample for this thread, interrupted at host address `rip`.
pub fn prof_sample(rip: usize) -> u64 {
    use crate::prof::*;
    use nyan_core::jit::phase;
    let g = GUEST.with(|g| g.get());
    if g.is_null() {
        return encode(KIND_OUTSIDE, 255, 0);
    }
    let g = unsafe { &*g };
    let id = g.prof_id;
    if g.depth == 0 {
        return encode(KIND_OUTSIDE, id, 0);
    }
    let host = g.in_host.load(Ordering::Relaxed);
    if host != 0 {
        return encode(KIND_HOST, id, host);
    }
    match phase::get() {
        phase::CODE => {
            let jits = std::iter::once(&g.jit).chain(g.sigjits.iter().map(|b| &**b));
            for jit in jits {
                if jit.owns(rip) {
                    return match jit.locate(rip) {
                        Some((map, _)) => encode(KIND_JIT, id, map.start),
                        None => match jit.region_at(rip) {
                            Some(map) => encode(KIND_ENTRY, id, map.start),
                            None => encode(KIND_JIT, id, 0),
                        },
                    };
                }
            }
            encode(KIND_OTHER, id, rip as u64)
        }
        phase::HELPER => encode(KIND_HELPER, id, g.cpu.pc),
        phase::TRANSLATE => encode(KIND_TRANSLATE, id, g.cpu.pc),
        _ => encode(KIND_DISPATCH, id, 0),
    }
}

/// Name of a profiler slot's thread.
pub fn thread_name(slot: u8) -> String {
    let tid = PROF_THREADS.lock().unwrap().get(slot as usize).copied().unwrap_or(0);
    let comm = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default();
    format!("{} ({tid})", if comm.is_empty() { "ended" } else { comm.trim() })
}

/// A grouping key for an instruction the interpreter runs (profiler).
pub fn insn_class(word: u32) -> String {
    use nyan_core::decode::{Insn, decode};
    match decode(word) {
        Insn::Simd(w) => {
            let g = nyan_core::simd::classify(w);
            // Group, then the fields that pick the operation (U, size, opcode).
            format!("SIMD {g:?} U{} sz{} op{:05b} {}", (w >> 29) & 1, (w >> 22) & 3, (w >> 11) & 31, if w >> 30 & 1 == 1 { "Q" } else { "" })
        }
        other => {
            let d = format!("{other:?}");
            d.split([' ', '{', '(']).next().unwrap_or("").to_owned()
        }
    }
}

/// For crash messages: what ARM code on this thread is doing (if any).
pub fn thread_state() -> String {
    let g = GUEST.with(|g| g.get());
    if g.is_null() {
        return String::new();
    }
    let g = unsafe { &*g };
    let host = g.in_host.load(Ordering::Relaxed);
    if g.depth == 0 {
        return "; no ARM code running on this thread".to_owned();
    }
    let what = if host != 0 { format!("in {}", thunks::name_at(host)) } else { format!("near {}", describe(g.cpu.pc)) };
    format!("; ARM code (depth {}) {what}, called from {}", g.depth, describe(g.cpu.x[30]))
}

/// The ARM stack (lowest address, size) of the thread `pthread`, if it runs
/// ARM code.
pub fn stack_of(pthread: u64) -> Option<(u64, u64)> {
    let all = ALL.lock().unwrap();
    all.iter().rev().map(|&p| unsafe { &*(p as *const Guest) }).find(|g| g.pthread == pthread).map(|g| (g.stack_top - STACK_SIZE, STACK_SIZE))
}

/// Diagnostics on demand: setting the property debug.nyanslator.dump to a
/// new value (any) makes the app log, within two seconds, where every thread
/// running ARM code is, its translator's numbers and the process memory, and
/// then a three-second profile of those threads. Works on an app that hangs.
pub fn start_diagnostics() {
    std::thread::spawn(|| {
        let mut last = crate::prop_value("debug.nyanslator.dump").unwrap_or_default();
        let mut round = 0u64;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            round += 1;
            if round % 5 == 0 {
                reap();
            }
            let now = crate::prop_value("debug.nyanslator.dump").unwrap_or_default();
            if now != last {
                last = now;
                dump();
            }
        }
    });
}

fn dump() {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mem: Vec<&str> = status.lines().filter(|l| l.starts_with("VmRSS") || l.starts_with("VmSwap")).collect();
    reap();
    log::info(&format!(
        "dump: {}; thread contexts freed at exit {}, reaped {}",
        mem.join(", ").replace('\t', " "),
        FREED_AT_EXIT.load(Ordering::Relaxed),
        REAPED.load(Ordering::Relaxed)
    ));
    if let Some(c) = CACHE.get() {
        let (used, cap) = c.code_use();
        log::info(&format!("dump: shared code {} of {} MiB, {} regions", used >> 20, cap >> 20, c.regions()));
    }
    let mut threads = Vec::new();
    {
        let all = ALL.lock().unwrap();
        for &p in all.iter() {
            let g = unsafe { &*(p as *const Guest) };
            let comm = std::fs::read_to_string(format!("/proc/self/task/{}/comm", g.tid)).unwrap_or_default();
            let host = g.in_host.load(Ordering::Relaxed);
            let (pc, lr, depth) = unsafe {
                (std::ptr::read_volatile(&g.cpu.pc), std::ptr::read_volatile(&g.cpu.x[30]), std::ptr::read_volatile(&g.depth))
            };
            let st = unsafe { std::ptr::read_volatile(&g.jit.stats) };
            let at = if host != 0 { format!("in {}", thunks::name_at(host)) } else { format!("near {}", describe(pc)) };
            log::info(&format!(
                "  {} ({}) depth {depth}: {at}, lr {}; translated {} insns in {:.2} s ({} lost races), {} IC, {} dropped, {} dispatches ({} SVC, {} table misses, {} x86 by pointer), {} signal translators",
                comm.trim(),
                g.tid,
                describe(lr),
                st.insns,
                st.translate_ns as f64 / 1e9,
                st.lost_races,
                st.ic,
                st.invalidated,
                st.dispatches,
                st.svc_exits,
                st.table_misses,
                st.foreign_stops,
                g.sigjits.len()
            ));
            threads.push(g.tid);
        }
    }
    crate::prof::snapshot(&threads, 3);
}

/// Developer aid (property debug.nyanslator.wallprof=1): where the game's
/// main threads spend wall-clock time, waits included (the CPU profiler only
/// sees running time). Every 2 ms each Unity thread is looked at: the x86
/// function it is in (or ARM code) and whether it runs or sleeps. Every 15 s
/// the shares go to logcat.
pub fn start_wallprof() {
    use std::collections::HashMap;
    if crate::prop_value("debug.nyanslator.wallprof").as_deref() != Some("1") {
        return;
    }
    std::thread::spawn(|| {
        // tid -> (name, (place, state, kernel wait) -> samples). State: R
        // running, S asleep, D uninterruptible (disk); the kernel function a
        // sleeping thread waits in comes from wchan (an app's /proc files
        // belong to root, so the owner-only syscall file is not readable).
        let mut stats: HashMap<i32, (String, HashMap<(u64, u8, String), u64>)> = HashMap::new();
        let mut last = std::time::Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(2));
            let threads: Vec<(i32, u64)> = {
                let all = ALL.lock().unwrap();
                all.iter()
                    .map(|&p| {
                        let g = unsafe { &*(p as *const Guest) };
                        (g.tid, g.in_host.load(Ordering::Relaxed))
                    })
                    .collect()
            };
            for (tid, host) in threads {
                let e = stats.entry(tid).or_insert_with(|| {
                    let comm = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default();
                    (comm.trim().to_owned(), HashMap::new())
                });
                if !(e.0.starts_with("Unity") || e.0.starts_with("Job.")) {
                    continue;
                }
                // Field 3 of stat: R running, S/D sleeping.
                let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).unwrap_or_default();
                let state = stat.rsplit(')').next().and_then(|r| r.trim_start().bytes().next()).unwrap_or(b'?');
                let wait = if state == b'R' {
                    String::new()
                } else {
                    std::fs::read_to_string(format!("/proc/self/task/{tid}/wchan")).unwrap_or_default()
                };
                *e.1.entry((host, state, wait)).or_default() += 1;
            }
            if last.elapsed().as_secs() >= 15 {
                last = std::time::Instant::now();
                let mut list: Vec<_> = stats.iter().filter(|(_, (_, m))| !m.is_empty()).collect();
                // Busiest first: samples where the thread really ran (every
                // thread gets the same number of samples). Asleep inside an x86
                // function does not count: several threads share the name
                // UnityMain and a sleeping one pushed the main thread out.
                list.sort_by_key(|(_, (_, m))| {
                    std::cmp::Reverse(m.iter().filter(|((_, st, _), _)| *st == b'R').map(|(_, c)| *c).sum::<u64>())
                });
                log::info("wallprof: wall-clock time of the Unity threads (last 15 s)");
                for (tid, (name, m)) in list.iter().take(10) {
                    let total: u64 = m.values().sum();
                    let run: u64 = m.iter().filter(|((_, st, _), _)| *st == b'R').map(|(_, c)| c).sum();
                    let mut v: Vec<_> = m.iter().collect();
                    v.sort_by_key(|x| std::cmp::Reverse(*x.1));
                    let parts: Vec<String> = v
                        .iter()
                        .take(10)
                        .map(|((h, st, wchan), c)| {
                            let place = if *h == 0 { "ARM code".to_owned() } else { short_name(&thunks::name_at(*h)) };
                            let wait = match *st {
                                b'R' => String::new(),
                                st => format!(
                                    " ({} {})",
                                    if st == b'D' { "disk" } else { "asleep" },
                                    if wchan.is_empty() || wchan == "0" { "?" } else { wchan.as_str() }
                                ),
                            };
                            format!("{:.1}% {}{}", 100.0 * **c as f64 / total as f64, place, wait)
                        })
                        .collect();
                    log::info(&format!(
                        "  {name} ({tid}): running {:.0}%: {}",
                        100.0 * run as f64 / total as f64,
                        parts.join(", ")
                    ));
                }
                for (_, (_, m)) in stats.iter_mut() {
                    m.clear();
                }
            }
        }
    });
}

/// "0x7c.. (x86 /apex/.../libc.so+0x68100 pthread_cond_wait)" -> the symbol
/// (or library+offset when there is none).
fn short_name(full: &str) -> String {
    let inner = full.rsplit('(').next().unwrap_or(full).trim_end_matches(')');
    let last = inner.rsplit(' ').next().unwrap_or(inner);
    let last = last.rsplit('/').next().unwrap_or(last);
    last.chars().take(48).collect()
}

/// Developer aid (property debug.nyanslator.watch=1): every 5 s, where each
/// thread running ARM code is: in which x86 function, or near which pc.
pub fn start_watchdog() {
    unsafe extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
    }
    let mut v = [0 as std::ffi::c_char; 92];
    unsafe { __system_property_get(c"debug.nyanslator.watch".as_ptr(), v.as_mut_ptr()) };
    if v[0] != b'1' as std::ffi::c_char {
        return;
    }
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let all = ALL.lock().unwrap();
            for &p in all.iter() {
                let g = unsafe { &*(p as *const Guest) };
                let comm = std::fs::read_to_string(format!("/proc/self/task/{}/comm", g.tid)).unwrap_or_default();
                let host = g.in_host.load(Ordering::Relaxed);
                let (pc, lr, depth) = unsafe {
                    (
                        std::ptr::read_volatile(&g.cpu.pc),
                        std::ptr::read_volatile(&g.cpu.x[30]),
                        std::ptr::read_volatile(&g.depth),
                    )
                };
                let at = if host != 0 { format!("in {}", thunks::name_at(host)) } else { format!("near {}", describe(pc)) };
                log::info(&format!("watch: {} ({}) depth {depth}: {at}, lr {}", comm.trim(), g.tid, describe(lr)));
            }
        }
    });
}

/// A description of a fault at host address `rip` if it is in this thread's
/// translated code: the ARM instruction and the guest registers.
pub fn fault_report(rip: usize, gregs: &[u64; 23], fault: u64) -> Option<String> {
    let g = GUEST.with(|g| g.get());
    if g.is_null() {
        return None;
    }
    let guest = unsafe { &*g };
    if !guest.jit.owns(rip) {
        return None;
    }
    let Some((map, pc)) = guest.jit.locate(rip) else {
        return Some(format!("fault address {fault:#x}, host pc {rip:#x} (region unknown)"));
    };
    // R encoding -> index in gregs (R8..R15 first, then rdi rsi rbp rbx rdx rax rcx rsp).
    const GREG: [usize; 16] = [13, 14, 12, 11, 15, 10, 9, 8, 0, 1, 2, 3, 4, 5, 6, 7];
    let mut x = [0u64; 32];
    x[..31].copy_from_slice(&guest.cpu.x[..31]);
    x[31] = guest.cpu.sp;
    for (i, r) in map.cache.iter().enumerate() {
        if let Some(r) = r {
            x[i] = gregs[GREG[*r as usize]];
        }
    }
    let word = unsafe { (pc as *const u32).read() };
    let mut s = format!("fault address {fault:#x}, ARM instruction {word:#010x} at {}, region {}", describe(pc), describe(pc_of_region(map)));
    for (i, v) in x.iter().enumerate() {
        if i % 4 == 0 {
            s.push_str("\n  ");
        }
        let name = if i == 31 { "sp".to_owned() } else { format!("x{i}") };
        let cached = if map.cache[i].is_some() { "*" } else { " " };
        s.push_str(&format!("{name:>3}{cached}{v:016x}  "));
    }
    Some(s)
}

fn pc_of_region(map: &nyan_core::jit::CodeMap) -> u64 {
    map.insns.first().map_or(0, |&(_, pc)| pc)
}

/// An address for messages: guest library and offset, or the x86 library
/// and symbol that contain it.
pub fn describe(addr: u64) -> String {
    if addr & 7 == 0 {
        let t = thunks::name_at(addr);
        if !t.is_empty() {
            return format!("{addr:#x} (thunk for {t})");
        }
    }
    if let Some(l) = crate::loader::lib_at(addr) {
        return format!("{addr:#x} ({}+{:#x})", l.path.rsplit('/').next().unwrap_or(""), addr - l.bias);
    }
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: u64,
        sname: *const std::ffi::c_char,
        saddr: u64,
    }
    unsafe extern "C" {
        fn dladdr(addr: u64, info: *mut DlInfo) -> i32;
    }
    let mut info = DlInfo { fname: std::ptr::null(), fbase: 0, sname: std::ptr::null(), saddr: 0 };
    if unsafe { dladdr(addr, &mut info) } != 0 && !info.fname.is_null() {
        let name = |p: *const std::ffi::c_char| {
            if p.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned() }
        };
        return format!("{addr:#x} (x86 {}+{:#x} {})", name(info.fname), addr - info.fbase, name(info.sname));
    }
    format!("{addr:#x}")
}

/// Runs guest code on `jit` until it returns to the exit thunk.
fn run_loop(g: *mut Guest, jit: *mut Jit, entry: u64) {
    loop {
        let stop = unsafe { (*jit).run(&mut (*g).cpu) };
        match stop {
            Stop::Svc(thunks::EXIT) => break,
            Stop::Svc(thunks::HOSTCALL) => {
                let thunk = unsafe { (*g).cpu.pc } - 4;
                let outer = unsafe { (*g).in_host.swap(thunk, Ordering::Relaxed) };
                thunks::dispatch(unsafe { &mut (*g).cpu });
                unsafe { (*g).in_host.store(outer, Ordering::Relaxed) };
            }
            Stop::Svc(0) => crate::syscall::handle(unsafe { &mut (*g).cpu }),
            Stop::Svc(n) => log::fatal(&format!("svc #{n:#x} at {:#x}", unsafe { (*g).cpu.pc } - 4)),
            Stop::Undefined { pc, word } => {
                let c = unsafe { &(*g).cpu };
                log::fatal(&format!(
                    "unsupported instruction {word:#010x} at {} (lr {}, entry {}, sp {:#x})",
                    describe(pc),
                    describe(c.x[30]),
                    describe(entry),
                    c.sp
                ))
            }
            Stop::Budget => {}
            Stop::Foreign(pc) => unsafe { call_foreign(g, pc) },
        }
    }
}

/// Host call from translated code (`svc #HOSTCALL` of a thunk, see
/// `nyan_core::jit::set_inline_svc`): the same as the guest loop does for
/// it, without leaving translated code.
pub fn inline_hostcall(cpu: &mut Cpu, _imm: u16) {
    let g = current();
    let thunk = cpu.pc - 4;
    let outer = unsafe { (*g).in_host.swap(thunk, Ordering::Relaxed) };
    thunks::dispatch(cpu);
    unsafe { (*g).in_host.store(outer, Ordering::Relaxed) };
}

/// Whether `pc` is x86 code of a system library (not ARM code).
fn is_host_code(pc: u64) -> bool {
    #[repr(C)]
    struct DlInfo {
        fname: *const std::ffi::c_char,
        fbase: u64,
        sname: *const std::ffi::c_char,
        saddr: u64,
    }
    unsafe extern "C" {
        fn dladdr(addr: u64, info: *mut DlInfo) -> i32;
    }
    let mut info = DlInfo { fname: std::ptr::null(), fbase: 0, sname: std::ptr::null(), saddr: 0 };
    unsafe { dladdr(pc, &mut info) != 0 && !info.fname.is_null() }
}

/// ARM code called an x86 function through a pointer it got from x86 code
/// (OpenSL ES and Vulkan interface tables, for example): call it like a
/// thunk would, then return to the ARM caller.
unsafe fn call_foreign(g: *mut Guest, pc: u64) {
    let cpu = unsafe { &mut (*g).cpu };
    let mut x = [0u64; 8];
    x.copy_from_slice(&cpu.x[..8]);
    x[0] = crate::jni::to_host(x[0]);
    let outer = unsafe { (*g).in_host.swap(pc, Ordering::Relaxed) };
    let ret = unsafe { crate::abi::call_host(pc, &x, &thunks::fp_args(cpu), cpu.sp, 8) };
    unsafe { (*g).in_host.store(outer, Ordering::Relaxed) };
    let cpu = unsafe { &mut (*g).cpu };
    cpu.x[0] = ret.rax;
    cpu.x[1] = ret.rdx;
    cpu.v[0] = [ret.xmm0, 0];
    cpu.pc = cpu.x[30];
}

/// Runs the ARM signal handler `handler` for a signal that interrupted this
/// thread (x86 ucontext `host_uc`). The handler sees the thread's ARM
/// registers as they were (also when the signal hit translated code, where
/// some live in x86 registers) and runs below its stack frames, with an
/// ARM64 ucontext; afterwards everything is as before.
pub fn run_signal(handler: u64, sig: i32, info: u64, host_uc: *mut u8) {
    let g = current();
    let guest = unsafe { &mut *g };
    let gregs = unsafe { &*(host_uc.add(40) as *const [u64; 23]) };
    let rip = gregs[16] as usize;
    let saved = guest.cpu.clone();
    let mut live = saved.clone();
    // Interrupted inside translated code: cached registers are in x86 ones.
    const GREG: [usize; 16] = [13, 14, 12, 11, 15, 10, 9, 8, 0, 1, 2, 3, 4, 5, 6, 7];
    let jits = std::iter::once(&guest.jit).chain(guest.sigjits.iter().map(|b| &**b));
    for jit in jits {
        if !jit.owns(rip) {
            continue;
        }
        if let Some((map, pc)) = jit.locate(rip) {
            for (i, r) in map.cache.iter().enumerate() {
                if let Some(r) = r {
                    let v = gregs[GREG[*r as usize]];
                    if i == 31 { live.sp = v } else { live.x[i] = v }
                }
            }
            live.pc = pc;
        }
        break;
    }
    // Below the interrupted frames (or at the top if ARM code is not running).
    let top = if guest.depth == 0 { guest.stack_top - 256 } else { (live.sp - 256) & !15 };
    // ARM64 ucontext: flags, link, stack (24), sigmask (8 + 120 unused),
    // then at 176 the sigcontext: fault_address, x0..x30, sp, pc, pstate.
    const UC_SIZE: u64 = 4608;
    let uc = (top - UC_SIZE) & !15;
    unsafe {
        std::ptr::write_bytes(uc as *mut u8, 0, UC_SIZE as usize);
        let put = |off: u64, v: u64| ((uc + off) as *mut u64).write(v);
        put(40, (host_uc.add(296) as *const u64).read()); // signal mask
        put(176, (info as *const u64).add(2).read()); // si_addr
        for i in 0..31 {
            put(184 + 8 * i as u64, live.x[i]);
        }
        put(432, live.sp);
        put(440, live.pc);
        put(448, live.nzcv as u64);
    }
    guest.cpu = live.clone();
    let cpu = &mut guest.cpu;
    cpu.x[0] = sig as u64;
    cpu.x[1] = info;
    cpu.x[2] = uc;
    cpu.sp = uc - 16;
    cpu.x[30] = thunks::exit_address();
    cpu.pc = handler;
    let level = guest.sig_depth;
    while guest.sigjits.len() <= level {
        guest.sigjits.push(Box::new(signal_jit()));
    }
    let jit: *mut Jit = &raw mut *guest.sigjits[level];
    guest.sig_depth += 1;
    guest.depth += 1;
    run_loop(g, jit, handler);
    let guest = unsafe { &mut *g };
    guest.depth -= 1;
    guest.sig_depth -= 1;
    let new_pc = unsafe { ((uc + 440) as *const u64).read() };
    if new_pc != live.pc {
        log::warn(&format!("signal {sig}: the ARM handler moved pc to {} (not supported yet)", describe(new_pc)));
    }
    guest.cpu = saved;
}

/// DT_INIT_ARRAY of a freshly loaded library, in order.
pub fn run_initializers(lib: &GuestLib) {
    for f in &lib.init_functions {
        call(*f, &[0, 0, 0], &[], &[]);
    }
}
