//! ARM64 Linux system calls on x86-64 Linux.
//!
//! Both use the same kernel, so most calls only need their number changed.
//! Structures whose layout differs between the two (struct stat) are
//! converted. ARM code and x86 code share the address space, so pointers
//! pass through unchanged.

use nyan_core::interp::Cpu;

use crate::sys::syscall6;

const ENOSYS: i64 = 38;
const ENOMEM: i64 = 12;

/// ARM64 number -> x86-64 number, for calls whose arguments match.
fn same_args(nr: u64) -> Option<u64> {
    Some(match nr {
        17 => 79,   // getcwd
        23 => 32,   // dup
        24 => 292,  // dup3
        25 => 72,   // fcntl
        29 => 16,   // ioctl
        34 => 258,  // mkdirat
        35 => 263,  // unlinkat
        48 => 269,  // faccessat
        56 => 257,  // openat
        57 => 3,    // close
        59 => 293,  // pipe2
        61 => 217,  // getdents64
        62 => 8,    // lseek
        63 => 0,    // read
        64 => 1,    // write
        65 => 19,   // readv
        66 => 20,   // writev
        67 => 17,   // pread64
        68 => 18,   // pwrite64
        78 => 267,  // readlinkat
        93 => 60,   // exit
        94 => 231,  // exit_group
        96 => 218,  // set_tid_address
        98 => 202,  // futex
        101 => 35,  // nanosleep
        113 => 228, // clock_gettime
        114 => 229, // clock_getres
        124 => 24,  // sched_yield
        129 => 62,  // kill
        131 => 234, // tgkill
        135 => 14,  // rt_sigprocmask
        160 => 63,  // uname
        167 => 157, // prctl
        169 => 96,  // gettimeofday
        172 => 39,  // getpid
        173 => 110, // getppid
        174 => 102, // getuid
        175 => 107, // geteuid
        176 => 104, // getgid
        177 => 108, // getegid
        178 => 186, // gettid
        215 => 11,  // munmap
        216 => 25,  // mremap
        222 => 9,   // mmap
        226 => 10,  // mprotect
        233 => 28,  // madvise
        278 => 318, // getrandom
        _ => return None,
    })
}

pub fn handle(cpu: &mut Cpu) {
    let nr = cpu.x[8];
    let a = &cpu.x;
    let (a0, a1, a2, a3, a4, a5) = (a[0], a[1], a[2], a[3], a[4], a[5]);
    let ret: i64 = if let Some(x) = same_args(nr) {
        unsafe { syscall6(x, a0, a1, a2, a3, a4, a5) }
    } else {
        match nr {
            // brk: the heap break belongs to the host's C library; the guest's
            // allocator falls back to mmap.
            214 => -ENOMEM,
            // fstat, newfstatat: struct stat differs.
            80 => stat_call(5, a0, 0, a1, 0),
            79 => stat_call(262, a0, a1, a2, a3),
            // Signals are not translated yet: accept and ignore.
            132 | 134 => 0, // sigaltstack, rt_sigaction
            _ => {
                eprintln!("nyan-run: unsupported system call {nr}");
                -ENOSYS
            }
        }
    };
    cpu.x[0] = ret as u64;
}

/// fstat (x86 5) or newfstatat (x86 262) into an ARM64 struct stat at `out`.
fn stat_call(x86_nr: u64, fd: u64, path: u64, out: u64, flags: u64) -> i64 {
    let mut st = [0u64; 18]; // x86-64 struct stat: 144 bytes
    let p = st.as_mut_ptr() as u64;
    let r = unsafe {
        if x86_nr == 5 { syscall6(5, fd, p, 0, 0, 0, 0) } else { syscall6(262, fd, path, p, flags, 0, 0) }
    };
    if r < 0 {
        return r;
    }
    let (dev, ino, nlink) = (st[0], st[1], st[2]);
    let mode = st[3] as u32;
    let uid = (st[3] >> 32) as u32;
    let gid = st[4] as u32;
    let (rdev, size, blksize, blocks) = (st[5], st[6], st[7], st[8]);
    // ARM64 (asm-generic) struct stat: 128 bytes.
    let mut o = [0u8; 128];
    let put64 = |o: &mut [u8; 128], at: usize, v: u64| o[at..at + 8].copy_from_slice(&v.to_le_bytes());
    let put32 = |o: &mut [u8; 128], at: usize, v: u32| o[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put64(&mut o, 0, dev);
    put64(&mut o, 8, ino);
    put32(&mut o, 16, mode);
    put32(&mut o, 20, nlink as u32);
    put32(&mut o, 24, uid);
    put32(&mut o, 28, gid);
    put64(&mut o, 32, rdev);
    put64(&mut o, 48, size);
    put32(&mut o, 56, blksize as u32);
    put64(&mut o, 64, blocks);
    for i in 0..6 {
        put64(&mut o, 72 + i * 8, st[9 + i]); // atime, mtime, ctime (sec, nsec)
    }
    unsafe { std::ptr::copy_nonoverlapping(o.as_ptr(), out as *mut u8, 128) };
    0
}
