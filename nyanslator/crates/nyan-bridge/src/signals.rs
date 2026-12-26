//! Signal handlers installed by ARM code.
//!
//! sigaction() from ARM code records the ARM handler and installs `relay`
//! for the signal; `relay` runs the ARM handler on the interrupted thread
//! (see `guest::run_signal`). Il2cpp's garbage collector stops threads this
//! way (SIGPWR to suspend, SIGXCPU to resume).
//!
//! Fault signals (SIGSEGV and friends) are only recorded for now: those
//! stay with ART and the crash reporter.

use std::ffi::c_int;
use std::sync::atomic::{AtomicU64, Ordering};

use nyan_core::interp::Cpu;

use crate::{guest, log};

/// struct sigaction of 64-bit bionic (ARM64 and x86-64 alike).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigAction {
    pub flags: c_int,
    pub handler: usize,
    pub mask: u64,
    pub restorer: usize,
}

pub const SA_SIGINFO: c_int = 4;
pub const SA_ONSTACK: c_int = 0x0800_0000;
const SA_RESTART: c_int = 0x1000_0000;
const SA_NODEFER: c_int = 0x4000_0000;
const SA_RESETHAND: c_int = 0x8000_0000u32 as c_int;
const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

unsafe extern "C" {
    pub fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
}

const NSIG: usize = 65;
static HANDLER: [AtomicU64; NSIG] = [const { AtomicU64::new(0) }; NSIG];
static FLAGS: [AtomicU64; NSIG] = [const { AtomicU64::new(0) }; NSIG];
static MASK: [AtomicU64; NSIG] = [const { AtomicU64::new(0) }; NSIG];
/// Whether ARM code set an action for the signal.
static SET: [AtomicU64; NSIG] = [const { AtomicU64::new(0) }; NSIG];

/// Signals that report faults: recorded, not installed.
fn is_fault(sig: usize) -> bool {
    matches!(sig, 4 | 5 | 6 | 7 | 8 | 11 | 16 | 31)
}

/// The ARM code's current action for `sig`.
fn guest_action(sig: usize) -> SigAction {
    if SET[sig].load(Ordering::Acquire) != 0 {
        return SigAction {
            flags: FLAGS[sig].load(Ordering::Relaxed) as c_int,
            handler: HANDLER[sig].load(Ordering::Relaxed) as usize,
            mask: MASK[sig].load(Ordering::Relaxed),
            restorer: 0,
        };
    }
    // Never set from ARM code: what the process has, unless that is an x86
    // handler (ARM code cannot call it; it sees the default).
    let mut old = SigAction { flags: 0, handler: 0, mask: 0, restorer: 0 };
    unsafe { sigaction(sig as c_int, std::ptr::null(), &mut old) };
    if old.handler as u64 > SIG_IGN {
        old = SigAction { flags: 0, handler: 0, mask: 0, restorer: 0 };
    }
    old.restorer = 0;
    old
}

fn set_guest_action(sig: usize, act: &SigAction) -> c_int {
    HANDLER[sig].store(act.handler as u64, Ordering::Relaxed);
    FLAGS[sig].store(act.flags as u32 as u64, Ordering::Relaxed);
    MASK[sig].store(act.mask, Ordering::Relaxed);
    SET[sig].store(1, Ordering::Release);
    if is_fault(sig) {
        if act.handler as u64 > SIG_IGN {
            log::info(&format!("ARM handler for signal {sig} recorded (fault signals stay with the crash reporter)"));
        }
        return 0;
    }
    let host = if act.handler as u64 <= SIG_IGN {
        SigAction { flags: act.flags & !SA_ONSTACK, handler: act.handler, mask: act.mask, restorer: 0 }
    } else {
        let flags = (act.flags & (SA_RESTART | SA_NODEFER | SA_RESETHAND)) | SA_SIGINFO;
        SigAction { flags, handler: relay as usize, mask: act.mask, restorer: 0 }
    };
    unsafe { sigaction(sig as c_int, &host, std::ptr::null_mut()) }
}

/// sigaction(sig, act, oldact) / sigaction64 from ARM code.
pub fn sigaction_wrap(cpu: &mut Cpu, _: u32) {
    let (sig, act, old) = (cpu.x[0] as usize, cpu.x[1], cpu.x[2]);
    if sig == 0 || sig >= NSIG {
        cpu.x[0] = -1i64 as u64;
        return;
    }
    if old != 0 {
        unsafe { (old as *mut SigAction).write_unaligned(guest_action(sig)) };
    }
    let mut r = 0;
    if act != 0 {
        let a = unsafe { (act as *const SigAction).read_unaligned() };
        r = set_guest_action(sig, &a);
    }
    cpu.x[0] = r as i64 as u64;
}

/// signal(sig, handler) / bsd_signal: returns the previous handler.
pub fn signal_wrap(cpu: &mut Cpu, _: u32) {
    let (sig, handler) = (cpu.x[0] as usize, cpu.x[1]);
    if sig == 0 || sig >= NSIG {
        cpu.x[0] = u64::MAX; // SIG_ERR
        return;
    }
    let old = guest_action(sig).handler as u64;
    set_guest_action(sig, &SigAction { flags: SA_RESTART, handler: handler as usize, mask: 0, restorer: 0 });
    cpu.x[0] = old;
}

/// The x86 handler for signals ARM code handles.
extern "C" fn relay(sig: c_int, info: *mut u8, uc: *mut u8) {
    let s = sig as usize;
    if s >= NSIG {
        return;
    }
    let handler = HANDLER[s].load(Ordering::Relaxed);
    if handler <= SIG_IGN {
        return;
    }
    if FLAGS[s].load(Ordering::Relaxed) as c_int & SA_RESETHAND != 0 {
        HANDLER[s].store(SIG_DFL, Ordering::Relaxed);
    }
    let errno = unsafe { *errno_location() };
    guest::run_signal(handler, sig, info as u64, uc);
    unsafe { *errno_location() = errno };
}

unsafe extern "C" {
    #[link_name = "__errno"]
    fn errno_location() -> *mut c_int;
}
