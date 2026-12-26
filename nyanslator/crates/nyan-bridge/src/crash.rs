//! Crash reports for apps running ARM code: a fault in translated code is
//! reported with its ARM instruction, library and registers, any other one
//! with its x86 function and what ARM code on the thread was doing. Then the
//! process ends without a system crash report (see `log::exit_quietly`).
//! ART's own handlers (implicit null checks, stack overflow) run first.

use std::ffi::c_int;

use crate::{guest, log};

use crate::signals::{SA_ONSTACK, SA_SIGINFO, SigAction, sigaction};

const SIGNALS: [c_int; 5] = [4, 6, 7, 8, 11]; // SIGILL, SIGABRT, SIGBUS, SIGFPE, SIGSEGV
const NONE: SigAction = SigAction { flags: 0, handler: 0, mask: 0, restorer: 0 };
static mut OLD: [SigAction; 5] = [NONE; 5]; // kept for a later hand-over

pub fn install() {
    for (i, &sig) in SIGNALS.iter().enumerate() {
        let act = SigAction { flags: SA_SIGINFO | SA_ONSTACK, handler: handler as usize, mask: 0, restorer: 0 };
        unsafe { sigaction(sig, &act, &raw mut OLD[i]) };
    }
}

/// x86-64 ucontext: uc_mcontext.gregs starts at byte 40.
const REG_RIP: usize = 16;
const REG_R11: usize = 3;

extern "C" fn handler(sig: c_int, info: *mut u8, uc: *mut u8) {
    let gregs = unsafe { &mut *(uc.add(40) as *mut [u64; 23]) };
    let fault = unsafe { (info.add(16) as *const u64).read() };
    // x86 code calling an ARM function through a plain pointer (a callback
    // ARM code gave to an Android API): ARM code is not executable for x86,
    // so the call lands here right at its target. Continue in the trampoline
    // entry instead, as if the pointer had been a trampoline all along; the
    // return address is still on the stack, so it returns to the caller.
    let rip = gregs[REG_RIP];
    if sig == 11 && fault == rip && crate::loader::lib_at(rip).is_some() {
        gregs[REG_R11] = crate::trampoline::native_desc(rip);
        gregs[REG_RIP] = crate::trampoline::entry_address();
        return;
    }
    if let Some(report) = guest::fault_report(gregs[REG_RIP] as usize, gregs, fault) {
        log::error(&format!("signal {sig} in translated code: {report}"));
        log::crashed();
        log::exit_quietly();
    }
    // Anywhere else (x86 code): what and where, and what ARM code was doing.
    let code = unsafe { (info.add(8) as *const i32).read() };
    log::error(&format!(
        "signal {sig} (code {code}) at {}, fault address {fault:#x}, rsp {:#x}{}\n  rdi {}  rsi {}  rdx {}  rcx {}  rax {:#x}",
        guest::describe(gregs[REG_RIP]),
        gregs[15],
        guest::thread_state(),
        guest::describe(gregs[8]),
        guest::describe(gregs[9]),
        guest::describe(gregs[12]),
        guest::describe(gregs[14]),
        gregs[13],
    ));
    log::crashed();
    log::exit_quietly();
}
