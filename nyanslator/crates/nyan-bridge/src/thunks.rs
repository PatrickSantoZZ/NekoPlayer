//! Thunks: guest-visible addresses that stand for x86 functions.
//!
//! Each thunk is two A64 instructions, `svc #0x4e59; ret`, in a region of
//! its own. When translated code executes the SVC, the guest loop calls
//! [`dispatch`], which finds the thunk by its address and makes the x86
//! call; the `ret` then returns to the ARM caller. ARM code never sees an
//! x86 address, so it can store, compare and call these like any function
//! pointer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

use nyan_core::interp::Cpu;

use crate::{abi, log, sys};

/// SVC immediate of a host call.
pub const HOSTCALL: u16 = 0x4e59;
/// SVC immediate that ends a call from x86 into ARM code.
pub const EXIT: u16 = 0x4e5a;

const CAPACITY: usize = 1 << 17;
const SVC_HOSTCALL: u32 = 0xd400_0001 | (HOSTCALL as u32) << 5;
const SVC_EXIT: u32 = 0xd400_0001 | (EXIT as u32) << 5;
const RET: u32 = 0xd65f_03c0;

/// How an x86 function wants its arguments.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Conv {
    /// Registers and stack as they are (see `abi::call_host`).
    Generic,
    /// A JNI function: x0 is ARM code's JNIEnv, the x86 function gets ART's.
    JniEnv,
    /// A JavaVM function: likewise for the JavaVM.
    JavaVm,
}

/// A host call handled in Rust: the CPU state and a tag of the caller's choice
/// (e.g. the JNI function index).
pub type Special = fn(&mut Cpu, u32);

#[derive(Clone)]
enum Kind {
    Host { f: u64, conv: Conv },
    Special { name: String, f: Special, tag: u32 },
    Missing(String),
    Exit,
}

struct Region {
    base: u64,
    /// What each thunk calls: set once when the thunk is made, then read
    /// without a lock (every host call reads it; a lock shared by the main
    /// and render threads cost a cache-line transfer per call).
    kinds: Box<[AtomicPtr<Kind>]>,
    /// Thunks made so far (the lock also serializes making them).
    count: Mutex<usize>,
    by_host: Mutex<HashMap<(u64, u8), u64>>,
}

impl Region {
    fn kind(&self, i: usize) -> Option<&Kind> {
        let p = self.kinds.get(i)?.load(Ordering::Acquire);
        if p.is_null() { None } else { Some(unsafe { &*p }) }
    }
}

fn region() -> &'static Region {
    static R: OnceLock<Region> = OnceLock::new();
    R.get_or_init(|| {
        let size = (CAPACITY * 8) as u64;
        let base = sys::mmap(0, size, sys::PROT_RW, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
            .unwrap_or_else(|e| log::fatal(&format!("thunk region: mmap error {e}")));
        let r = Region {
            base,
            kinds: (0..CAPACITY).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect(),
            count: Mutex::new(0),
            by_host: Mutex::new(HashMap::new()),
        };
        // Thunk 0 ends calls into ARM code.
        add(&r, Kind::Exit);
        r
    })
}

fn add(r: &Region, kind: Kind) -> u64 {
    let mut count = r.count.lock().unwrap();
    let i = *count;
    if i >= CAPACITY {
        log::fatal("thunk region full");
    }
    let addr = r.base + 8 * i as u64;
    let svc = if matches!(kind, Kind::Exit) { SVC_EXIT } else { SVC_HOSTCALL };
    unsafe {
        (addr as *mut u32).write(svc);
        ((addr + 4) as *mut u32).write(RET);
    }
    // Never freed: thunks live as long as the process.
    r.kinds[i].store(Box::into_raw(Box::new(kind)), Ordering::Release);
    *count = i + 1;
    addr
}

/// Where ARM code returns to when a call from x86 code is done.
pub fn exit_address() -> u64 {
    region().base
}

/// A thunk for the x86 function `f` (one per function and convention).
pub fn host_function(f: u64, conv: Conv) -> u64 {
    let r = region();
    let key = (f, conv as u8);
    if let Some(&a) = r.by_host.lock().unwrap().get(&key) {
        return a;
    }
    let a = add(r, Kind::Host { f, conv });
    r.by_host.lock().unwrap().insert(key, a);
    a
}

/// A thunk handled in Rust with the whole CPU state at hand.
pub fn special(name: &str, f: Special, tag: u32) -> u64 {
    add(region(), Kind::Special { name: name.to_owned(), f, tag })
}

/// A thunk for a symbol no library defines: calling it names it and stops.
pub fn missing(name: &str) -> u64 {
    add(region(), Kind::Missing(name.to_owned()))
}

/// Is `addr` a thunk?
pub fn is_thunk(addr: u64) -> bool {
    let r = region();
    addr >= r.base && addr < r.base + (CAPACITY * 8) as u64
}

/// Low 64 bits of v0..v7.
pub fn fp_args(cpu: &Cpu) -> [u64; 8] {
    let mut v = [0u64; 8];
    for (i, s) in v.iter_mut().enumerate() {
        *s = cpu.v[i][0];
    }
    v
}

/// What the thunk at `addr` calls, for diagnostics.
pub fn name_at(addr: u64) -> String {
    let r = region();
    if addr < r.base {
        return String::new();
    }
    let i = ((addr - r.base) / 8) as usize;
    match r.kind(i) {
        Some(Kind::Host { f, .. }) => crate::guest::describe(*f),
        Some(Kind::Special { name, .. }) => format!("{name} (wrapped)"),
        Some(Kind::Missing(name)) => format!("{name} (missing)"),
        Some(Kind::Exit) => "exit".to_owned(),
        None => String::new(),
    }
}

/// Makes the x86 call for the thunk ARM code just entered (cpu.pc is past
/// its SVC); results go to x0, x1 and v0.
pub fn dispatch(cpu: &mut Cpu) {
    let r = region();
    let i = ((cpu.pc - 4 - r.base) / 8) as usize;
    let Some(kind) = r.kind(i) else {
        log::fatal(&format!("host call from {:#x}: not a thunk", cpu.pc - 4))
    };
    match *kind {
        Kind::Host { f, conv } => {
            let mut x = [0u64; 8];
            x.copy_from_slice(&cpu.x[..8]);
            match conv {
                Conv::Generic => x[0] = crate::jni::to_host(x[0]),
                Conv::JniEnv => x[0] = crate::jni::host_env(x[0]),
                Conv::JavaVm => x[0] = crate::jni::host_vm(x[0]),
            }
            let ret = unsafe { abi::call_host(f, &x, &fp_args(cpu), cpu.sp, 8) };
            cpu.x[0] = ret.rax;
            cpu.x[1] = ret.rdx;
            cpu.v[0] = [ret.xmm0, 0];
        }
        Kind::Special { f, tag, .. } => f(cpu, tag),
        Kind::Missing(ref name) => log::fatal(&format!("ARM code called {name}, which no library defines (from {:#x})", cpu.x[30])),
        Kind::Exit => unreachable!("exit thunk is handled by the guest loop"),
    }
}
