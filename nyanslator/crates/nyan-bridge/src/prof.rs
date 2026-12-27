//! Sampling profiler (developer aid, property debug.nyanslator.prof=1 when
//! the app starts): every millisecond of CPU time of each thread that runs
//! ARM code, a SIGPROF records where it is (see `guest::prof_sample`); every
//! 15 s the totals go to the log.

use std::collections::HashMap;
use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::signals::{SA_SIGINFO, SigAction, sigaction};
use crate::{guest, log};

pub const KIND_JIT: u64 = 1; // value: guest pc of the region's start
pub const KIND_HELPER: u64 = 2; // value: guest pc of the interpreted instruction
pub const KIND_HOST: u64 = 3; // value: thunk / x86 function address
pub const KIND_TRANSLATE: u64 = 4;
pub const KIND_DISPATCH: u64 = 5;
pub const KIND_OUTSIDE: u64 = 6; // the thread runs no ARM code right now
pub const KIND_OTHER: u64 = 7; // value: x86 rip
pub const KIND_ENTRY: u64 = 8; // value: guest pc of the region whose entry code runs

const SIGPROF: c_int = 27;
const RING: usize = 1 << 22;

static ON: AtomicBool = AtomicBool::new(false);
static HEAD: AtomicUsize = AtomicUsize::new(0);
static mut SAMPLES: *mut u64 = std::ptr::null_mut();

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Turns the profiler on if the property asks for it.
pub fn init() {
    unsafe extern "C" {
        fn __system_property_get(name: *const std::ffi::c_char, value: *mut std::ffi::c_char) -> i32;
    }
    let mut v = [0 as std::ffi::c_char; 92];
    unsafe { __system_property_get(c"debug.nyanslator.prof".as_ptr(), v.as_mut_ptr()) };
    if v[0] != b'1' as std::ffi::c_char {
        return;
    }
    ready();
    ON.store(true, Ordering::Release);
    std::thread::spawn(report_loop);
    log::info("profiler on (1 sample per ms of CPU time per ARM thread)");
}

/// Sample buffer and SIGPROF handler, once.
fn ready() {
    static READY: std::sync::Once = std::sync::Once::new();
    READY.call_once(|| {
        let buf = vec![0u64; RING].into_boxed_slice();
        unsafe { SAMPLES = Box::leak(buf).as_mut_ptr() };
        let act = SigAction { flags: SA_SIGINFO | 0x1000_0000, handler: handler as usize, mask: 0, restorer: 0 };
        unsafe { sigaction(SIGPROF, &act, std::ptr::null_mut()) };
    });
}

/// Profiles the given threads (by id) for `secs` seconds of wall time, on
/// their CPU time, then logs the report (also for an app that already runs,
/// from the diagnostics thread). A thread that is gone is skipped: its CPU
/// clock id is made from the thread id, so nothing aborts on it.
pub fn snapshot(threads: &[i32], secs: u64) {
    unsafe extern "C" {
        fn timer_create(clock: c_int, sev: *mut u8, id: *mut usize) -> c_int;
        fn timer_settime(id: usize, flags: c_int, new: *const [i64; 4], old: *mut [i64; 4]) -> c_int;
        fn timer_delete(id: usize) -> c_int;
    }
    ready();
    HEAD.store(0, Ordering::Relaxed);
    let mut timers = Vec::new();
    for &tid in threads {
        // Linux: a thread's CPU clock is ~tid << 3 | CPUCLOCK_PERTHREAD (4) | CPUCLOCK_SCHED (2).
        let clock = (!tid) << 3 | 6;
        let mut sev = [0u8; 64];
        sev[8..12].copy_from_slice(&SIGPROF.to_le_bytes());
        sev[12..16].copy_from_slice(&4i32.to_le_bytes()); // SIGEV_THREAD_ID
        sev[16..20].copy_from_slice(&tid.to_le_bytes());
        let mut id = 0usize;
        if unsafe { timer_create(clock, sev.as_mut_ptr(), &mut id) } == 0 {
            let ms = [0i64, 1_000_000, 0, 1_000_000];
            unsafe { timer_settime(id, 0, &ms, std::ptr::null_mut()) };
            timers.push(id);
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(secs));
    for id in timers {
        unsafe { timer_delete(id) };
    }
    report();
}

/// Starts sampling the calling thread (on its CPU time).
pub fn start_thread() {
    if !enabled() {
        return;
    }
    unsafe extern "C" {
        fn timer_create(clock: c_int, sev: *mut u8, id: *mut usize) -> c_int;
        fn timer_settime(id: usize, flags: c_int, new: *const [i64; 4], old: *mut [i64; 4]) -> c_int;
        fn gettid() -> i32;
    }
    // struct sigevent: value (8), signo, notify, then the thread id.
    let mut sev = [0u8; 64];
    sev[8..12].copy_from_slice(&SIGPROF.to_le_bytes());
    sev[12..16].copy_from_slice(&4i32.to_le_bytes()); // SIGEV_THREAD_ID
    sev[16..20].copy_from_slice(&unsafe { gettid() }.to_le_bytes());
    let mut id = 0usize;
    if unsafe { timer_create(3, sev.as_mut_ptr(), &mut id) } != 0 {
        return; // CLOCK_THREAD_CPUTIME_ID
    }
    let ms = [0i64, 1_000_000, 0, 1_000_000]; // interval, value
    unsafe { timer_settime(id, 0, &ms, std::ptr::null_mut()) };
}

extern "C" fn handler(_sig: c_int, _info: *mut u8, uc: *mut u8) {
    let rip = unsafe { (uc.add(40) as *const u64).add(16).read() };
    let s = guest::prof_sample(rip as usize);
    let i = HEAD.fetch_add(1, Ordering::Relaxed);
    if i < RING {
        unsafe { SAMPLES.add(i).write(s) };
    }
}

/// kind (8 bits) | thread slot (8 bits) | value (48 bits).
pub fn encode(kind: u64, thread: u8, value: u64) -> u64 {
    kind << 56 | (thread as u64) << 48 | (value & 0xffff_ffff_ffff)
}

fn report_loop() {
    loop {
        std::thread::sleep(std::time::Duration::from_secs(15));
        report();
    }
}

fn kind_name(k: u64) -> &'static str {
    match k {
        KIND_JIT => "translated code",
        KIND_HELPER => "interpreter helper",
        KIND_HOST => "x86 system functions",
        KIND_TRANSLATE => "translating",
        KIND_DISPATCH => "dispatcher",
        KIND_OUTSIDE => "outside ARM code",
        KIND_ENTRY => "region entries",
        _ => "other x86 (Nyanslator glue)",
    }
}

fn report() {
    let n = HEAD.load(Ordering::Relaxed).min(RING);
    let all: &[u64] = unsafe { std::slice::from_raw_parts(SAMPLES, n) };
    let mut by_thread: HashMap<u8, HashMap<u64, u64>> = HashMap::new();
    let mut jit: HashMap<u64, u64> = HashMap::new();
    let mut helper: HashMap<u64, u64> = HashMap::new();
    let mut host: HashMap<u64, u64> = HashMap::new();
    let mut entry: HashMap<u64, u64> = HashMap::new();
    let mut helper_kind: HashMap<String, (u64, u32)> = HashMap::new();
    for &s in all {
        let (k, t, v) = (s >> 56, (s >> 48) as u8, s & 0xffff_ffff_ffff);
        *by_thread.entry(t).or_default().entry(k).or_default() += 1;
        match k {
            KIND_JIT => *jit.entry(v).or_default() += 1,
            KIND_HELPER => {
                *helper.entry(v).or_default() += 1;
                let word = unsafe { (v as *const u32).read() };
                let e = helper_kind.entry(guest::insn_class(word)).or_insert((0, word));
                e.0 += 1;
            }
            KIND_HOST => *host.entry(v).or_default() += 1,
            KIND_ENTRY => *entry.entry(v).or_default() += 1,
            _ => {}
        }
    }
    let pct = |x: u64| 100.0 * x as f64 / n.max(1) as f64;
    log::info(&format!("profile: {n} samples ({} s of CPU)", n / 1000));
    let mut threads: Vec<_> = by_thread.iter().map(|(t, m)| (*t, m.values().sum::<u64>(), m)).collect();
    threads.sort_by_key(|x| std::cmp::Reverse(x.1));
    for (t, total, m) in threads.iter().take(8) {
        let mut parts: Vec<_> = m.iter().collect();
        parts.sort_by_key(|x| std::cmp::Reverse(*x.1));
        let detail: Vec<String> =
            parts.iter().map(|(k, c)| format!("{} {:.0}%", kind_name(**k), 100.0 * **c as f64 / *total as f64)).collect();
        log::info(&format!("  thread {}: {:.1}% of samples: {}", guest::thread_name(*t), pct(*total), detail.join(", ")));
    }
    let top = |m: &HashMap<u64, u64>, count: usize| {
        let mut v: Vec<_> = m.iter().map(|(a, c)| (*a, *c)).collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        v.truncate(count);
        v
    };
    log::info("  interpreter helper by instruction kind:");
    let mut hk: Vec<_> = helper_kind.into_iter().collect();
    hk.sort_by_key(|x| std::cmp::Reverse((x.1).0));
    for (name, (c, example)) in hk.iter().take(30) {
        log::info(&format!("    {:5.2}%  {name}  (e.g. {example:08x})", pct(*c)));
    }
    log::info("  interpreter helper, top instructions:");
    for (pc, c) in top(&helper, 15) {
        let word = unsafe { (pc as *const u32).read() };
        log::info(&format!("    {:5.2}%  {word:08x} at {}", pct(c), guest::describe(pc)));
    }
    log::info("  translated code, top regions:");
    for (pc, c) in top(&jit, 25) {
        log::info(&format!("    {:5.2}%  {}", pct(c), guest::describe(pc)));
    }
    log::info("  region entries (loading registers), top regions:");
    for (pc, c) in top(&entry, 12) {
        log::info(&format!("    {:5.2}%  {}", pct(c), guest::describe(pc)));
    }
    log::info("  x86 system functions called from ARM code:");
    for (a, c) in top(&host, 15) {
        let name = crate::thunks::name_at(a);
        let name = if name.is_empty() { guest::describe(a) } else { name };
        log::info(&format!("    {:5.2}%  {}", pct(c), name.chars().take(140).collect::<String>()));
    }
    // Wall time includes waiting (a futex wait sleeps): calls say more.
    let (calls, futex) = crate::syscall::take_counts();
    let total: u64 = calls.iter().map(|c| c.1).sum();
    log::info(&format!("  system calls from ARM code since the last report: {total}"));
    for (nr, count, ns) in calls.iter().take(14) {
        log::info(&format!(
            "    {count:8} x {:<16} {:8.1} ms wall, {:6.1} us each",
            crate::syscall::name(*nr),
            *ns as f64 / 1e6,
            *ns as f64 / 1e3 / (*count).max(1) as f64
        ));
    }
    const FUTEX_NAMES: [&str; 16] = [
        "wait", "wake", "fd", "requeue", "cmp_requeue", "wake_op", "lock_pi", "unlock_pi", "trylock_pi", "wait_bitset",
        "wake_bitset", "wait_requeue_pi", "cmp_requeue_pi", "lock_pi2", "op14", "op15",
    ];
    let ops: Vec<String> =
        futex.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, c)| format!("{} {c}", FUTEX_NAMES[i])).collect();
    if !ops.is_empty() {
        log::info(&format!("    futex by operation: {}", ops.join(", ")));
    }
    if let Ok(m) = std::fs::read_to_string("/proc/self/smaps_rollup") {
        let keep = ["Rss:", "AnonHugePages:"];
        let lines: Vec<String> = m
            .lines()
            .filter(|l| keep.iter().any(|k| l.starts_with(k)))
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect();
        log::info(&format!("  memory: {}", lines.join(", ")));
    }
}
