//! ARM64 Linux system calls made by ARM code directly (`svc #0`), on x86-64.
//! (Almost everything goes through libc functions instead; see `thunks`.)
//!
//! Both use the same kernel, so most calls only need their number changed.
//! Structures whose layout differs between the two (struct stat) are
//! converted. ARM code and x86 code share the address space, so pointers
//! pass through unchanged.

use std::sync::atomic::{AtomicU64, Ordering};

use nyan_core::interp::Cpu;

/// Counted while the profiler runs (see `prof`): calls and wall time (ns) per
/// ARM64 system call number, and futex calls per operation.
const COUNTED: usize = 512;
static CALLS: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];
static NANOS: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];
static FUTEX_OPS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// The counts since the last call, busiest first: (number, calls, wall ns),
/// and futex calls per operation (index = FUTEX_* op).
pub fn take_counts() -> (Vec<(u64, u64, u64)>, [u64; 16]) {
    let mut out: Vec<(u64, u64, u64)> = (0..COUNTED)
        .filter_map(|n| {
            let calls = CALLS[n].swap(0, Ordering::Relaxed);
            let ns = NANOS[n].swap(0, Ordering::Relaxed);
            (calls > 0).then_some((n as u64, calls, ns))
        })
        .collect();
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    (out, std::array::from_fn(|i| FUTEX_OPS[i].swap(0, Ordering::Relaxed)))
}

/// Name of an ARM64 system call number (the common ones).
pub fn name(nr: u64) -> String {
    match nr {
        17 => "getcwd",
        22 => "epoll_pwait",
        23 => "dup",
        25 => "fcntl",
        29 => "ioctl",
        48 => "faccessat",
        56 => "openat",
        57 => "close",
        61 => "getdents64",
        62 => "lseek",
        63 => "read",
        64 => "write",
        65 => "readv",
        66 => "writev",
        67 => "pread64",
        68 => "pwrite64",
        73 => "ppoll",
        78 => "readlinkat",
        79 => "newfstatat",
        80 => "fstat",
        96 => "set_tid_address",
        98 => "futex",
        101 => "nanosleep",
        113 => "clock_gettime",
        115 => "clock_nanosleep",
        123 => "sched_getaffinity",
        124 => "sched_yield",
        129 => "kill",
        131 => "tgkill",
        135 => "rt_sigprocmask",
        167 => "prctl",
        172 => "getpid",
        178 => "gettid",
        214 => "brk",
        215 => "munmap",
        222 => "mmap",
        226 => "mprotect",
        232 => "mincore",
        233 => "madvise",
        278 => "getrandom",
        _ => return format!("#{nr}"),
    }
    .to_owned()
}

#[inline]
unsafe fn syscall6(n: u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i64 {
    let ret: i64;
    unsafe {
        std::arch::asm!("syscall",
            inlateout("rax") n as i64 => ret,
            in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, in("r8") e, in("r9") f,
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    ret
}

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
        19 => 290,  // eventfd2
        26 => 294,  // inotify_init1
        27 => 254,  // inotify_add_watch
        28 => 255,  // inotify_rm_watch
        30 => 251,  // ioprio_set
        31 => 252,  // ioprio_get
        33 => 259,  // mknodat
        36 => 266,  // symlinkat
        37 => 265,  // linkat
        38 => 264,  // renameat
        43 => 137,  // statfs
        44 => 138,  // fstatfs
        45 => 76,   // truncate
        46 => 77,   // ftruncate
        47 => 285,  // fallocate
        49 => 80,   // chdir
        50 => 81,   // fchdir
        52 => 91,   // fchmod
        53 => 268,  // fchmodat
        54 => 260,  // fchownat
        55 => 93,   // fchown
        69 => 295,  // preadv
        70 => 296,  // pwritev
        71 => 40,   // sendfile
        72 => 270,  // pselect6
        73 => 271,  // ppoll
        76 => 275,  // splice
        81 => 162,  // sync
        82 => 74,   // fsync
        83 => 75,   // fdatasync
        84 => 277,  // sync_file_range
        85 => 283,  // timerfd_create
        86 => 286,  // timerfd_settime
        87 => 287,  // timerfd_gettime
        88 => 280,  // utimensat
        99 => 273,  // set_robust_list
        100 => 274, // get_robust_list
        102 => 36,  // getitimer
        103 => 38,  // setitimer
        107 => 222, // timer_create
        108 => 224, // timer_gettime
        109 => 225, // timer_getoverrun
        110 => 223, // timer_settime
        111 => 226, // timer_delete
        115 => 230, // clock_nanosleep
        118 => 142, // sched_setparam
        119 => 144, // sched_setscheduler
        120 => 145, // sched_getscheduler
        121 => 143, // sched_getparam
        122 => 203, // sched_setaffinity
        123 => 204, // sched_getaffinity
        125 => 146, // sched_get_priority_max
        126 => 147, // sched_get_priority_min
        130 => 200, // tkill
        140 => 141, // setpriority
        141 => 140, // getpriority
        153 => 100, // times
        154 => 109, // setpgid
        155 => 121, // getpgid
        157 => 112, // setsid
        158 => 115, // getgroups
        163 => 97,  // getrlimit
        164 => 160, // setrlimit
        165 => 98,  // getrusage
        166 => 95,  // umask
        179 => 99,  // sysinfo
        198 => 41,  // socket
        199 => 53,  // socketpair
        200 => 49,  // bind
        201 => 50,  // listen
        202 => 43,  // accept
        203 => 42,  // connect
        204 => 51,  // getsockname
        205 => 52,  // getpeername
        206 => 44,  // sendto
        207 => 45,  // recvfrom
        208 => 54,  // setsockopt
        209 => 55,  // getsockopt
        210 => 48,  // shutdown
        211 => 46,  // sendmsg
        212 => 47,  // recvmsg
        223 => 221, // fadvise64
        227 => 26,  // msync
        228 => 149, // mlock
        229 => 150, // munlock
        232 => 27,  // mincore
        242 => 288, // accept4
        260 => 61,  // wait4
        261 => 302, // prlimit64
        276 => 316, // renameat2
        279 => 319, // memfd_create
        283 => 324, // membarrier
        284 => 325, // mlock2
        285 => 326, // copy_file_range
        291 => 332, // statx (same struct on both)
        293 => 334, // rseq
        270 => 310, // process_vm_readv
        271 => 311, // process_vm_writev
        _ => return None,
    })
}

pub fn handle(cpu: &mut Cpu) {
    if !crate::prof::enabled() {
        return handle_call(cpu);
    }
    let (nr, op) = (cpu.x[8], cpu.x[1]);
    let started = std::time::Instant::now();
    handle_call(cpu);
    if let Some(i) = Some(nr as usize).filter(|&i| i < COUNTED) {
        CALLS[i].fetch_add(1, Ordering::Relaxed);
        NANOS[i].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    if nr == 98 {
        FUTEX_OPS[(op & 0xf) as usize].fetch_add(1, Ordering::Relaxed);
    }
}

fn handle_call(cpu: &mut Cpu) {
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
                crate::log::warn(&format!("unsupported system call {nr}"));
                -ENOSYS
            }
        }
    };
    cpu.x[0] = ret as u64;
}

/// fstat (x86 5) or newfstatat (x86 262) into an ARM64 struct stat at `out`.
pub(crate) fn stat_call(x86_nr: u64, fd: u64, path: u64, out: u64, flags: u64) -> i64 {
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
