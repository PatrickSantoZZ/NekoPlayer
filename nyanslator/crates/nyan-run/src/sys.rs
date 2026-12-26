//! Raw x86-64 Linux system calls.

use std::arch::asm;

#[inline]
pub unsafe fn syscall6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!("syscall",
            inlateout("rax") n as i64 => ret,
            in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, in("r8") e, in("r9") f,
            lateout("rcx") _, lateout("r11") _,
            options(nostack));
    }
    ret
}

pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED_NOREPLACE: u64 = 0x100000;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const PROT_RW: u64 = 0x3;

/// Anonymous read/write memory, at `addr` exactly if given.
pub fn mmap_anon(addr: u64, len: u64) -> Result<u64, i64> {
    let flags = MAP_PRIVATE | MAP_ANONYMOUS | if addr != 0 { MAP_FIXED_NOREPLACE } else { 0 };
    let r = unsafe { syscall6(9, addr, len, PROT_RW, flags, u64::MAX, 0) };
    if (-4095..0).contains(&r) { Err(-r) } else { Ok(r as u64) }
}
