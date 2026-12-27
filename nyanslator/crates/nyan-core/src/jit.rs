//! The translator: ARM64 blocks to x86-64 machine code.
//!
//! Each block is decoded first; its most used guest registers live in x86
//! registers for the whole block (and across its loop back to its own start)
//! and are written back into [`Cpu`] (r15 points at it) when it is left.
//! Flags stay in x86 form until something needs them as NZCV: B.cond and
//! CSEL use the x86 flags directly. Hot instructions are translated directly;
//! the rare ones call the reference interpreter for that one instruction, so
//! every instruction the interpreter knows also runs translated.
//!
//! Generated code uses the System V calling convention on every host
//! (`extern "sysv64"`), so the same translator runs in Android and in the
//! unit tests on Windows.
//!
//! A block ends at the first branch, SVC or unknown instruction, or after
//! [`MAX_BLOCK`] instructions. It returns a status in rax: 0 = continue at
//! `cpu.pc`, 1 = SVC (`cpu.pc` past it), 2 = undefined instruction at `cpu.pc`.

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::decode::*;
use crate::interp::{Cpu, Stop, cond_holds};
use crate::x64::{Alu, Asm, Cc, Fixup, Mem, R, Sh, link_offset};

pub const MAX_BLOCK: usize = 64;

/// SVC: the immediate is in bits 16..32 of the status.
const STATUS_SVC: u64 = 1;
const STATUS_UNDEFINED: u64 = 2;
/// IC IVAU ran: drop the translations of cpu.ic_inval's cache line.
const STATUS_IC: u64 = 3;
/// Continue at cpu.pc through the dispatcher (an inline SVC moved pc).
const STATUS_REDISPATCH: u64 = 4;

/// Handler for an SVC that translated code calls directly instead of
/// stopping `Jit::run` (see [`set_inline_svc`]).
pub type SvcHook = fn(&mut Cpu, u16);

static INLINE_SVC: std::sync::OnceLock<(u16, SvcHook)> = std::sync::OnceLock::new();

/// Makes `svc #imm` a direct call of `hook` from translated code, with
/// every guest register in the Cpu and cpu.pc past the SVC: no return to the
/// dispatcher, no trip through `run`'s caller. For SVCs that are host calls
/// (thousands per frame in a game). The hook may change any register; if
/// it moves pc, execution continues there through the dispatcher. Set once,
/// before anything is translated.
pub fn set_inline_svc(imm: u16, hook: SvcHook) {
    let _ = INLINE_SVC.set((imm, hook));
}

fn inline_svc(imm: u16) -> bool {
    INLINE_SVC.get().is_some_and(|&(i, _)| i == imm)
}

/// Called by translated code for an inline SVC.
unsafe extern "sysv64" fn svc_inline(cpu: *mut Cpu, imm: u64) -> u64 {
    let cpu = unsafe { &mut *cpu };
    let next = cpu.pc;
    if let Some(&(_, hook)) = INLINE_SVC.get() {
        hook(cpu, imm as u16);
    }
    // A nested run (the hook called ARM code) left its own phase.
    phase::set(phase::CODE);
    if cpu.pc != next { STATUS_REDISPATCH } else { 0 }
}

const OFF_X: i32 = offset_of!(Cpu, x) as i32;
const OFF_SP: i32 = offset_of!(Cpu, sp) as i32;
const OFF_PC: i32 = offset_of!(Cpu, pc) as i32;
const OFF_TPIDR: i32 = offset_of!(Cpu, tpidr) as i32;
const OFF_EXCL_ADDR: i32 = offset_of!(Cpu, excl_addr) as i32;
const OFF_EXCL_SIZE: i32 = offset_of!(Cpu, excl_size) as i32;
const OFF_EXCL_V1: i32 = offset_of!(Cpu, excl_v1) as i32;
const OFF_EXCL_V2: i32 = offset_of!(Cpu, excl_v2) as i32;
const OFF_NZCV: i32 = offset_of!(Cpu, nzcv) as i32;
const OFF_FLAG_SAVE: i32 = offset_of!(Cpu, flag_save) as i32;
const OFF_V: i32 = offset_of!(Cpu, v) as i32;
const OFF_TABLE: i32 = offset_of!(Cpu, table) as i32;
const OFF_VTMP: i32 = offset_of!(Cpu, vtmp) as i32;
const OFF_HOST_SP: i32 = offset_of!(Cpu, host_sp) as i32;
const OFF_HOST_LIMIT: i32 = offset_of!(Cpu, host_limit) as i32;

// Cpu.vtmp takes legacy SSE memory operands (16-byte aligned).
const _: () = assert!(OFF_VTMP % 16 == 0 && std::mem::align_of::<Cpu>() >= 16);

/// 16-byte constants for SIMD code, aligned for SSE memory operands; rows
/// by the K_* indexes.
#[repr(C, align(16))]
struct Consts([[u8; 16]; 29]);
const K_16: usize = 0; // bytes 16, 32, 48, 64 in rows 0..=3
const K_70: usize = 4;
const K_SIGN: usize = 5; // sign bits of 8-, 16-, 32-, 64-bit lanes in rows 5..=8
const K_F65536: usize = 9;
const K_0F: usize = 10;
const K_POPCNT: usize = 11; // bits set in 0..=15
const K_REV64B: usize = 12; // pshufb: bytes reversed in each 64-bit lane
const K_REV32B: usize = 13; // ... in each 32-bit lane
const K_REV16B: usize = 14; // ... in each 16-bit lane
const K_EVEN8: usize = 15; // pshufb: even bytes low, odd bytes high
const K_EVEN16: usize = 16; // ... of 16-bit lanes
const K_INTERLEAVE8: usize = 17; // pshufb: the inverse of K_EVEN8
const K_DEINT4_8: usize = 18; // pshufb: 4 x 4 bytes transposed (its own inverse)
const K_DEINT4_16: usize = 19; // pshufb: 16-bit lanes a0 b0 c0 d0 a1 .. -> a0 a1 b0 b1 ..
const K_INT4_16: usize = 20; // the inverse of K_DEINT4_16
const K_REV4: usize = 21; // pshufb: the 4 bits of a nibble reversed
const K_REV4HI: usize = 22; // ... and moved to the high nibble
const K_FP32: usize = 23; // f32 |x| mask, 0.5, 1.0 in rows 23..=25
const K_FP64: usize = 26; // the same for f64 in rows 26..=28
static K: Consts = {
    let mut t = [[0u8; 16]; 29];
    let mut i = 0;
    while i < 16 {
        t[K_0F][i] = 0x0f;
        t[K_POPCNT][i] = (i as u32).count_ones() as u8;
        t[K_REV64B][i] = ((i & 8) | (7 - (i & 7))) as u8;
        t[K_REV32B][i] = ((i & !3) | (3 - (i & 3))) as u8;
        t[K_REV16B][i] = (i ^ 1) as u8;
        t[K_EVEN8][i] = if i < 8 { 2 * i } else { 2 * (i - 8) + 1 } as u8;
        t[K_EVEN16][i] = {
            let w = i / 2; // destination word
            let src = if w < 4 { 2 * w } else { 2 * (w - 4) + 1 };
            (2 * src + i % 2) as u8
        };
        t[K_INTERLEAVE8][i] = if i % 2 == 0 { i / 2 } else { 8 + i / 2 } as u8;
        t[K_DEINT4_8][i] = ((i % 4) * 4 + i / 4) as u8;
        {
            let r = ((i & 1) << 3 | (i & 2) << 1 | (i & 4) >> 1 | (i & 8) >> 3) as u8;
            t[K_REV4][i] = r;
            t[K_REV4HI][i] = r << 4;
            let (s32, s64) = (8 * (i % 4), 8 * (i % 8));
            t[K_FP32][i] = (0x7fff_ffffu32 >> s32) as u8;
            t[K_FP32 + 1][i] = (0x3f00_0000u32 >> s32) as u8;
            t[K_FP32 + 2][i] = (0x3f80_0000u32 >> s32) as u8;
            t[K_FP64][i] = (0x7fff_ffff_ffff_ffffu64 >> s64) as u8;
            t[K_FP64 + 1][i] = (0x3fe0_0000_0000_0000u64 >> s64) as u8;
            t[K_FP64 + 2][i] = (0x3ff0_0000_0000_0000u64 >> s64) as u8;
        }
        {
            // 16-bit lane h of the result, byte b of it.
            let (h, b) = (i / 2, i % 2);
            let (j, e) = (h / 2, h % 2); // component, element
            t[K_DEINT4_16][i] = (2 * (e * 4 + j) + b) as u8;
            let (e2, j2) = (h / 4, h % 4);
            t[K_INT4_16][i] = (2 * (j2 * 2 + e2) + b) as u8;
        }
        t[0][i] = 16;
        t[1][i] = 32;
        t[2][i] = 48;
        t[3][i] = 64;
        t[K_70][i] = 0x70;
        t[K_SIGN][i] = 0x80;
        if i % 2 == 1 {
            t[K_SIGN + 1][i] = 0x80;
        }
        if i % 4 == 3 {
            t[K_SIGN + 2][i] = 0x80;
        }
        if i % 8 == 7 {
            t[K_SIGN + 3][i] = 0x80;
        }
        // 65536.0f32 = 0x47800000
        t[K_F65536][i] = match i % 4 {
            2 => 0x80,
            3 => 0x47,
            _ => 0,
        };
        i += 1;
    }
    Consts(t)
};

/// pshufb masks for LD3 of 8- or 16-bit lanes: [variant][register j][block b]
/// with variant = size * 2 + q; lanes of other blocks (and the upper half
/// of 64-bit forms) select zero.
#[repr(C, align(16))]
struct Masks3([[[[u8; 16]; 3]; 3]; 4]);
static LD3_MASKS: Masks3 = {
    let mut t = [[[[0x80u8; 16]; 3]; 3]; 4];
    let mut v = 0;
    while v < 4 {
        let (ls, q) = (1usize << (v / 2), v % 2 == 1);
        let mut j = 0;
        while j < 3 {
            let mut b = 0;
            while b < 3 {
                let mut d = 0;
                while d < if q { 16 } else { 8 } {
                    let (i, k) = (d / ls, d % ls);
                    let off = (3 * i + j) * ls + k;
                    if off / 16 == b {
                        t[v][j][b][d] = (off % 16) as u8;
                    }
                    d += 1;
                }
                b += 1;
            }
            j += 1;
        }
        v += 1;
    }
    Masks3(t)
};
/// The same for ST3: [variant][block b][register j].
static ST3_MASKS: Masks3 = {
    let mut t = [[[[0x80u8; 16]; 3]; 3]; 4];
    let mut v = 0;
    while v < 4 {
        let (ls, q) = (1usize << (v / 2), v % 2 == 1);
        let total = if q { 48 } else { 24 };
        let mut b = 0;
        while b < 3 {
            let mut d = 0;
            while d < 16 {
                let off = 16 * b + d;
                if off < total {
                    let (pos, k) = (off / ls, off % ls);
                    let (i, j) = (pos / 3, pos % 3);
                    t[v][b][j][d] = (i * ls + k) as u8;
                }
                d += 1;
            }
            b += 1;
        }
        v += 1;
    }
    Masks3(t)
};

/// Whether the host has PCLMULQDQ (carry-less multiply).
fn have_pclmul() -> bool {
    use std::sync::OnceLock;
    static PCLMUL: OnceLock<bool> = OnceLock::new();
    *PCLMUL.get_or_init(|| std::arch::is_x86_feature_detected!("pclmulqdq"))
}

/// Whether the host has F16C (half-precision conversions).
fn have_f16c() -> bool {
    use std::sync::OnceLock;
    static F16C: OnceLock<bool> = OnceLock::new();
    *F16C.get_or_init(|| std::arch::is_x86_feature_detected!("f16c"))
}

/// Host stack native calls may use below a region entry's frame: 16 bytes
/// per open call, so 4096 nested calls; deeper ones are plain jumps.
const NATIVE_STACK: i32 = 64 << 10;

/// BL / BLR as x86 calls and RET as x86 ret where the return address
/// matches (developer switch NYAN_NO_NATIVE_CALLS=1 turns it off): returns
/// then hit the CPU's return prediction instead of an indirect jump.
fn native_calls() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NYAN_NO_NATIVE_CALLS").is_none())
}

/// mfence for barriers and release stores as before (developer switch
/// NYAN_MFENCE=1, for comparisons).
fn old_fences() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NYAN_MFENCE").is_some())
}

/// Leaves translated code: back to the region entry's frame (native calls
/// may have left return addresses below it), callee-saved registers, ret.
/// rax holds the status.
fn emit_frame_exit(a: &mut Asm) {
    a.load(3, Rsp, R15, OFF_HOST_SP);
    a.alu_ri(Alu::Add, true, Rsp, 24);
    for r in [R15, R14, R13, R12, Rbp, Rbx] {
        a.pop(r);
    }
    a.ret();
}

type BlockFn = unsafe extern "sysv64" fn(*mut Cpu) -> u64;

/// Executable memory for translated code.
struct ExecMem {
    base: *mut u8,
    size: usize,
    used: usize,
}

impl ExecMem {
    fn new(size: usize) -> ExecMem {
        ExecMem { base: unsafe { alloc_exec(size) }, size, used: 0 }
    }

    fn add(&mut self, code: &[u8]) -> usize {
        let start = (self.used + 15) & !15;
        assert!(start + code.len() <= self.size, "translation cache full");
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), self.base.add(start), code.len()) };
        self.used = start + code.len();
        self.base as usize + start
    }
}

impl Drop for ExecMem {
    fn drop(&mut self) {
        unsafe { free_exec(self.base, self.size) };
    }
}

#[cfg(windows)]
unsafe fn free_exec(base: *mut u8, _size: usize) {
    unsafe extern "system" {
        fn VirtualFree(addr: *mut u8, size: usize, kind: u32) -> i32;
    }
    unsafe { VirtualFree(base, 0, 0x8000) }; // MEM_RELEASE
}

#[cfg(all(unix, target_arch = "x86_64"))]
unsafe fn free_exec(base: *mut u8, size: usize) {
    unsafe {
        std::arch::asm!("syscall",
            inlateout("rax") 11i64 => _, in("rdi") base, in("rsi") size,
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
}

#[cfg(windows)]
unsafe fn alloc_exec(size: usize) -> *mut u8 {
    unsafe extern "system" {
        fn VirtualAlloc(addr: *mut u8, size: usize, kind: u32, protect: u32) -> *mut u8;
    }
    let p = unsafe { VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 0x40) };
    assert!(!p.is_null(), "VirtualAlloc failed");
    p
}

/// 2 MiB pages for translated code, only with the developer switch
/// NYAN_HUGE=1: hot code is spread over a large cache, but in the emulator
/// (guest memory in 4 KiB host pages) Azur Lane's lobby measured no gain.
fn huge_pages() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NYAN_HUGE").is_some())
}

/// Asks the kernel for transparent huge pages on the 2 MiB-aligned part of
/// `[p, p + len)` (a hint: nothing changes where they are off).
#[cfg(all(unix, target_arch = "x86_64"))]
fn advise_huge(p: *mut u8, len: usize) {
    const HUGE: usize = 2 << 20;
    if !huge_pages() {
        return;
    }
    let start = (p as usize + HUGE - 1) & !(HUGE - 1);
    let end = (p as usize + len) & !(HUGE - 1);
    if end <= start {
        return;
    }
    unsafe {
        std::arch::asm!("syscall",
            inlateout("rax") 28i64 => _, in("rdi") start, in("rsi") end - start, in("rdx") 14u64, // MADV_HUGEPAGE
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
}

#[cfg(not(all(unix, target_arch = "x86_64")))]
fn advise_huge(_p: *mut u8, _len: usize) {}

#[cfg(all(unix, target_arch = "x86_64"))]
unsafe fn alloc_exec(size: usize) -> *mut u8 {
    let ret: i64;
    unsafe {
        std::arch::asm!("syscall",
            inlateout("rax") 9i64 => ret,
            in("rdi") 0u64, in("rsi") size, in("rdx") 7u64, in("r10") 0x22u64, in("r8") u64::MAX, in("r9") 0u64,
            lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    assert!(!(-4095..0).contains(&ret), "mmap for translated code failed: {}", -ret);
    advise_huge(ret as *mut u8, size);
    ret as *mut u8
}

/// What the translator is doing on this thread, for sampling profilers
/// (read from a signal handler on the same thread).
pub mod phase {
    use std::cell::Cell;
    /// Running translated code (or a dispatch lookup inside it).
    pub const CODE: u8 = 0;
    /// Translating a new region.
    pub const TRANSLATE: u8 = 1;
    /// The interpreter runs one instruction for translated code (cpu.pc).
    pub const HELPER: u8 = 2;
    /// The dispatcher between regions.
    pub const DISPATCH: u8 = 3;
    thread_local! {
        pub(crate) static PHASE: Cell<u8> = const { Cell::new(DISPATCH) };
    }
    pub fn get() -> u8 {
        PHASE.with(|p| p.get())
    }
    #[inline]
    pub(crate) fn set(v: u8) {
        PHASE.with(|p| p.set(v));
    }
}

/// Runs one instruction in the interpreter on behalf of translated code.
unsafe extern "sysv64" fn helper_exec(cpu: *mut Cpu, word: u32) -> u64 {
    phase::set(phase::HELPER);
    let cpu = unsafe { &mut *cpu };
    let r = match unsafe { cpu.exec(decode(word), word) } {
        None => 0,
        Some(Stop::Svc(imm)) => STATUS_SVC | (imm as u64) << 16,
        Some(_) => STATUS_UNDEFINED,
    };
    phase::set(phase::CODE);
    r
}

/// Bit i set if `cond` holds for NZCV = i.
fn cond_mask(cond: u8) -> u32 {
    (0..16u32).filter(|&i| cond_holds(cond, i << 28)).fold(0, |m, i| m | 1 << i)
}

/// One slot of a thread's lookup table, used by the dispatcher and by
/// translated code (indirect branches look their target up inline).
#[derive(Clone, Copy)]
#[repr(C)]
struct Slot {
    pc: u64,
    /// Entry with prologue, for the dispatcher.
    entry: usize,
    /// Entry after the prologue, for jumps from other blocks.
    body: usize,
    _pad: u64,
}

const SLOT_BITS: u32 = 16;
const SLOTS: usize = 1 << SLOT_BITS;

/// Translated code, shared by the translators of all threads that use it
/// (one [`Jit`] per thread): a region is translated once per process, not
/// once per thread.
///
/// Code is only ever added. Changes that other threads may be running
/// through are single aligned stores: a jump's rel32 field (linking a jump
/// to a new region) and the 8-byte patch site at a region's body (dropping
/// it). Lookups from signal handlers ([`Cache::locate`], [`Cache::owns`])
/// take no lock.
pub struct Cache {
    base: usize,
    size: usize,
    used: AtomicUsize,
    /// Lookup table size of the translators using this cache (the mask is
    /// part of the translated code).
    slots: usize,
    inner: Mutex<Inner>,
    maps: MapList,
    /// Regions dropped so far (length of `Inner::dropped`): a translator that
    /// has seen fewer clears their slots from its table first.
    epoch: AtomicUsize,
    /// Bumped by every invalidation, also one that dropped nothing: a
    /// translation made while code changed is made anew.
    changes: AtomicU64,
}

struct Inner {
    mem: ExecMem,
    /// pc -> (entry, body)
    blocks: HashMap<u64, (usize, usize)>,
    /// Jumps waiting for a block at this pc: addresses of their rel32 fields.
    pending: HashMap<u64, Vec<usize>>,
    /// Guest code page (pc >> 12) -> indices into `maps` of the regions with
    /// instructions on it, for dropping translations of changed code.
    pages: HashMap<u64, Vec<usize>>,
    /// Start pcs of the dropped regions, in order.
    dropped: Vec<u64>,
}

// SAFETY: the raw memory behind ExecMem is owned by it alone; access goes
// through the cache's mutex.
unsafe impl Send for ExecMem {}

/// The regions' code maps in translation order (so by address), readable
/// without a lock: chunks of pointers, each set once and never moved.
struct MapList {
    chunks: Box<[AtomicPtr<AtomicPtr<CodeMap>>]>,
    len: AtomicUsize,
}

const MAP_CHUNK: usize = 4096;
const MAP_CHUNKS: usize = 1024;

impl MapList {
    fn new() -> MapList {
        MapList { chunks: (0..MAP_CHUNKS).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect(), len: AtomicUsize::new(0) }
    }

    fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    /// The map at `i` (< len()).
    fn get(&self, i: usize) -> &CodeMap {
        let chunk = self.chunks[i / MAP_CHUNK].load(Ordering::Acquire);
        unsafe { &*(*chunk.add(i % MAP_CHUNK)).load(Ordering::Acquire) }
    }

    /// Appends a map (callers hold the cache's mutex) and returns its index.
    fn push(&self, m: CodeMap) -> usize {
        let i = self.len.load(Ordering::Relaxed);
        assert!(i < MAP_CHUNK * MAP_CHUNKS, "too many translated regions");
        if i % MAP_CHUNK == 0 {
            let chunk: Box<[AtomicPtr<CodeMap>]> =
                (0..MAP_CHUNK).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
            self.chunks[i / MAP_CHUNK].store(Box::into_raw(chunk) as *mut AtomicPtr<CodeMap>, Ordering::Release);
        }
        let chunk = self.chunks[i / MAP_CHUNK].load(Ordering::Relaxed);
        unsafe { (*chunk.add(i % MAP_CHUNK)).store(Box::into_raw(Box::new(m)), Ordering::Release) };
        self.len.store(i + 1, Ordering::Release);
        i
    }
}

impl Drop for MapList {
    fn drop(&mut self) {
        let n = *self.len.get_mut();
        for (c, chunk) in self.chunks.iter_mut().enumerate() {
            let p = *chunk.get_mut();
            if p.is_null() {
                break;
            }
            for j in 0..MAP_CHUNK.min(n.saturating_sub(c * MAP_CHUNK)) {
                drop(unsafe { Box::from_raw((*p.add(j)).load(Ordering::Relaxed)) });
            }
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, MAP_CHUNK)) });
        }
    }
}

impl Cache {
    /// A cache with room for `bytes` of translated code, for translators
    /// with lookup tables of `slots` entries (a power of two, 32 bytes each).
    pub fn new(bytes: usize, slots: usize) -> Arc<Cache> {
        assert!(slots.is_power_of_two());
        let mem = ExecMem::new(bytes);
        Arc::new(Cache {
            base: mem.base as usize,
            size: bytes,
            used: AtomicUsize::new(0),
            slots,
            maps: MapList::new(),
            epoch: AtomicUsize::new(0),
            changes: AtomicU64::new(0),
            inner: Mutex::new(Inner {
                mem,
                blocks: HashMap::new(),
                pending: HashMap::new(),
                pages: HashMap::new(),
                dropped: Vec::new(),
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A thread that panicked while holding it left nothing half done
        // that matters more than going on.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The region and guest instruction whose code contains `host`. Takes
    /// no lock (safe in a signal handler).
    pub fn locate(&self, host: usize) -> Option<(&CodeMap, u64)> {
        let (mut lo, mut hi) = (0, self.maps.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.maps.get(mid).entry <= host { lo = mid + 1 } else { hi = mid }
        }
        let m = self.maps.get(lo.checked_sub(1)?);
        if host >= m.end {
            return None;
        }
        let off = (host - m.entry) as u32;
        let j = m.insns.partition_point(|&(o, _)| o <= off).checked_sub(1)?;
        Some((m, m.insns[j].1))
    }

    /// The region whose code contains `host`, also before its first
    /// instruction (entry code); for profilers.
    pub fn region_at(&self, host: usize) -> Option<&CodeMap> {
        let (mut lo, mut hi) = (0, self.maps.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.maps.get(mid).entry <= host { lo = mid + 1 } else { hi = mid }
        }
        let m = self.maps.get(lo.checked_sub(1)?);
        (host < m.end).then_some(m)
    }

    /// Whether `host` is inside this cache's code memory.
    pub fn owns(&self, host: usize) -> bool {
        host >= self.base && host < self.base + self.size
    }

    /// Bytes of translated code so far, and the capacity.
    pub fn code_use(&self) -> (usize, usize) {
        (self.used.load(Ordering::Relaxed), self.size)
    }

    /// Regions translated so far.
    pub fn regions(&self) -> usize {
        self.maps.len()
    }

    /// Drops every translation of guest code in [addr, addr + len): code
    /// there changed (IC IVAU). Each such region is removed from the lookup
    /// structures, and the patch site at its body (where direct jumps from
    /// other regions arrive) becomes a jump to a stub that leaves to the
    /// dispatcher at the region's start pc, which translates it anew. The
    /// translators of other threads clear the region from their tables at
    /// their next dispatch. Returns the number of regions dropped.
    pub fn invalidate(&self, addr: u64, len: u64) -> usize {
        let end = addr + len;
        let mut guard = self.lock();
        let inner = &mut *guard;
        self.changes.fetch_add(1, Ordering::AcqRel);
        let mut hit: Vec<usize> = Vec::new();
        for page in (addr >> 12)..=((end - 1) >> 12) {
            if let Some(v) = inner.pages.get(&page) {
                for &i in v {
                    let m = self.maps.get(i);
                    if !m.dead.load(Ordering::Relaxed) && m.insns.iter().any(|&(_, pc)| pc >= addr && pc < end) {
                        hit.push(i);
                    }
                }
            }
        }
        hit.sort_unstable();
        hit.dedup();
        for &i in &hit {
            let m = self.maps.get(i);
            let (start, body) = (m.start, m.body);
            m.dead.store(true, Ordering::Relaxed);
            inner.blocks.remove(&start);
            inner.dropped.push(start);
            // Stub: the global registers back, cpu.pc = start, status 0, then
            // the common epilogue.
            let mut a = Asm::default();
            for &(i, h) in globals() {
                a.store(3, R15, Translator::slot(i), h);
            }
            a.mov_ri(Rax, start);
            a.store(3, R15, OFF_PC, Rax);
            a.alu_rr(Alu::Xor, false, Rax, Rax);
            emit_frame_exit(&mut a);
            let stub = inner.mem.add(&a.buf);
            unsafe { patch_site(body, stub) };
            self.used.store(inner.mem.used, Ordering::Relaxed);
        }
        self.epoch.store(inner.dropped.len(), Ordering::Release);
        hit.len()
    }
}

/// A thread's translator: its own lookup table over a [`Cache`] that may be
/// shared with other threads.
pub struct Jit {
    cache: Arc<Cache>,
    table: Box<[Slot]>,
    /// Dropped regions of the cache already cleared from `table`.
    seen: usize,
    /// Says whether a pc about to be translated is not ARM code (for
    /// example a function of the host's own libraries reached through a
    /// function pointer); such a pc stops `run` with `Stop::Foreign`.
    pub foreign: Option<fn(u64) -> bool>,
    pub stats: Stats,
}

/// Translated code of one region: for finding the guest instruction behind
/// a host address (faults, diagnostics).
pub struct CodeMap {
    pub entry: usize,
    pub end: usize,
    /// (offset from entry, guest pc) of each instruction's code.
    pub insns: Vec<(u32, u64)>,
    /// x86 register (R encoding) holding each guest register x0..x30, sp.
    pub cache: [Option<u8>; 32],
    /// Guest pc of the region's entry, and its code after the prologue.
    pub start: u64,
    body: usize,
    /// Dropped (its guest code changed).
    pub dead: AtomicBool,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    /// Blocks and instructions this thread translated.
    pub blocks: u64,
    pub insns: u64,
    pub helper_insns: u64,
    /// Regions this thread translated that another thread had translated
    /// meanwhile (the work was thrown away).
    pub lost_races: u64,
    /// IC IVAU instructions run, and the regions they dropped.
    pub ic: u64,
    pub invalidated: u64,
    /// Returns to the dispatcher (each costs a call from Rust and a lookup).
    pub dispatches: u64,
    /// Dispatches that came back with an SVC (system and host calls), and
    /// lookups the thread's table missed.
    pub svc_exits: u64,
    pub table_misses: u64,
    /// Stops at x86 code reached by a pointer (each a table miss too).
    pub foreign_stops: u64,
    /// Time this thread spent translating (nanoseconds; regions it lost
    /// races for included).
    pub translate_ns: u64,
}

impl Default for Jit {
    fn default() -> Self {
        Self::new()
    }
}

/// A lookup table of empty slots (pc 0: no guest code lives at address 0).
/// Zeroed memory from the allocator: for a large table that is fresh pages
/// the system only provides once touched, so a thread that runs little code
/// pays for little of its table.
fn zeroed_table(slots: usize) -> Box<[Slot]> {
    let layout = std::alloc::Layout::array::<Slot>(slots).expect("table layout");
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut Slot;
        assert!(!p.is_null(), "lookup table allocation failed");
        Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, slots))
    }
}

#[inline]
fn slot_of(pc: u64, mask: usize) -> usize {
    ((pc >> 2) as usize) & mask
}

/// Turns the 8-byte NOP at `site` (8-byte aligned) into a jump to `target`
/// (jmp rel32 + a 3-byte NOP), in one store: other threads may run there.
unsafe fn patch_site(site: usize, target: usize) {
    let rel = (target as i64 - (site as i64 + 5)) as i32 as u32 as u64;
    let v = 0xe9 | rel << 8 | 0x00_1f_0f << 40;
    unsafe { (*(site as *const AtomicU64)).store(v, Ordering::Release) };
}

/// Points the rel32 jump field at `field` (4-byte aligned) to `target`, in
/// one store: other threads may be running that code.
unsafe fn patch(field: usize, target: usize) {
    let rel = target as i64 - (field as i64 + 4);
    debug_assert!(field % 4 == 0);
    unsafe { (*(field as *const AtomicU32)).store(rel as i32 as u32, Ordering::Release) };
}

impl Jit {
    pub fn new() -> Jit {
        Jit::with_capacity(256 << 20)
    }

    /// A translator with its own cache of `bytes` for translated code.
    pub fn with_capacity(bytes: usize) -> Jit {
        Jit::with_sizes(bytes, SLOTS)
    }

    /// The same with a lookup table of `slots` entries (a power of two, 32
    /// bytes each). A smaller table only costs more trips through the
    /// dispatcher when many targets collide.
    pub fn with_sizes(bytes: usize, slots: usize) -> Jit {
        Jit::shared(&Cache::new(bytes, slots))
    }

    /// A translator over `cache`, which other threads' translators may use
    /// too.
    pub fn shared(cache: &Arc<Cache>) -> Jit {
        Jit {
            cache: cache.clone(),
            table: zeroed_table(cache.slots),
            seen: cache.epoch.load(Ordering::Acquire),
            foreign: None,
            stats: Stats::default(),
        }
    }

    pub fn cache(&self) -> &Arc<Cache> {
        &self.cache
    }

    /// Runs translated code until an SVC or an unknown instruction.
    ///
    /// # Safety
    /// Executes guest code.
    pub unsafe fn run(&mut self, cpu: &mut Cpu) -> Stop {
        let mask = self.table.len() - 1;
        loop {
            self.stats.dispatches += 1;
            if self.cache.epoch.load(Ordering::Acquire) != self.seen {
                self.forget_dropped();
            }
            let pc = cpu.pc;
            let slot = slot_of(pc, mask);
            let entry = if self.table[slot].pc == pc && pc != 0 {
                self.table[slot].entry
            } else {
                self.stats.table_misses += 1;
                let known = self.cache.lock().blocks.get(&pc).copied();
                let (entry, body) = match known {
                    Some(b) => b,
                    None => {
                        if self.foreign.is_some_and(|f| f(pc)) {
                            self.stats.foreign_stops += 1;
                            return Stop::Foreign(pc);
                        }
                        phase::set(phase::TRANSLATE);
                        let t0 = std::time::Instant::now();
                        let r = self.translate(pc);
                        self.stats.translate_ns += t0.elapsed().as_nanos() as u64;
                        phase::set(phase::DISPATCH);
                        r
                    }
                };
                self.table[slot] = Slot { pc, entry, body, _pad: 0 };
                entry
            };
            cpu.table = self.table.as_ptr() as u64;
            let f: BlockFn = unsafe { std::mem::transmute(entry) };
            phase::set(phase::CODE);
            let status = unsafe { f(cpu) };
            phase::set(phase::DISPATCH);
            match status {
                0 => {}
                s if s & 0xffff == STATUS_SVC => {
                    self.stats.svc_exits += 1;
                    return Stop::Svc((s >> 16) as u16);
                }
                STATUS_REDISPATCH => {}
                STATUS_IC => {
                    self.stats.ic += 1;
                    self.stats.invalidated += self.cache.invalidate(cpu.ic_inval, 64) as u64;
                }
                _ => {
                    let word = unsafe { (cpu.pc as *const u32).read() };
                    return Stop::Undefined { pc: cpu.pc, word };
                }
            }
        }
    }

    /// Clears the regions other threads dropped from this thread's table.
    #[cold]
    fn forget_dropped(&mut self) {
        let mask = self.table.len() - 1;
        let inner = self.cache.lock();
        for &pc in &inner.dropped[self.seen..] {
            let slot = slot_of(pc, mask);
            if self.table[slot].pc == pc {
                self.table[slot] = Slot { pc: 0, entry: 0, body: 0, _pad: 0 };
            }
        }
        self.seen = inner.dropped.len();
    }

    /// The region and guest instruction whose code contains `host`.
    pub fn locate(&self, host: usize) -> Option<(&CodeMap, u64)> {
        self.cache.locate(host)
    }

    /// See [`Cache::region_at`].
    pub fn region_at(&self, host: usize) -> Option<&CodeMap> {
        self.cache.region_at(host)
    }

    /// Developer aid: translates the region at `pc` without running it and
    /// returns its x86 code and the (offset, guest pc) of each instruction.
    pub fn inspect(&mut self, pc: u64) -> (Vec<u8>, Vec<(u32, u64)>) {
        let (entry, _) = self.translate(pc);
        let maps = &self.cache.maps;
        let map = (0..maps.len()).rev().map(|i| maps.get(i)).find(|m| m.entry == entry).expect("translated region");
        let code = unsafe { std::slice::from_raw_parts(map.entry as *const u8, map.end - map.entry) }.to_vec();
        (code, map.insns.clone())
    }

    /// Drops every translation of guest code in [addr, addr + len) (see
    /// [`Cache::invalidate`]).
    pub fn invalidate(&mut self, addr: u64, len: u64) {
        self.stats.invalidated += self.cache.invalidate(addr, len) as u64;
    }

    /// Bytes of translated code so far, and the capacity (for diagnostics;
    /// may be read from another thread).
    pub fn code_use(&self) -> (usize, usize) {
        self.cache.code_use()
    }

    /// Whether `host` is inside this translator's code memory.
    pub fn owns(&self, host: usize) -> bool {
        self.cache.owns(host)
    }

    /// Translates the region at `start` (without holding the cache's lock),
    /// then adds it to the cache unless another thread was faster.
    fn translate(&mut self, start: u64) -> (usize, usize) {
        loop {
            let changes = self.cache.changes.load(Ordering::Acquire);
            let (blocks, inline) = discover(start);
            let region = layout(blocks, &inline);
            let all: Vec<(u64, u32, Insn)> = region.iter().flat_map(|b| b.iter().copied()).collect();
            let labels: Vec<u64> = region.iter().map(|b| b[0].0).collect();
            let mut t = Translator::new(start, &all, labels);
            t.slot_mask = self.cache.slots - 1;
            t.clean_in = region.iter().zip(clean_at_starts(&region, &inline)).map(|(b, (s, d))| (b[0].0, s, d)).collect();
            t.dirty_in = region.iter().zip(dirty_at_starts(&region, &inline)).map(|(b, (g, v))| (b[0].0, g, v)).collect();
            t.inline = inline;
            for b in &region {
                let (last, rest) = b.split_last().unwrap();
                if b.len() <= 4
                    && matches!(last.2, Insn::BCond { cond, .. } if cond < 14)
                    && rest.iter().all(|(_, _, i)| Translator::keeps_flags(i))
                {
                    t.tails.insert(b[0].0, b.clone());
                }
            }
            t.prologue();
            // The patch site for dropping the region: an aligned 8-byte NOP
            // where jumps from other regions arrive.
            t.a.align(8);
            let body_off = t.a.pos();
            t.a.nop(8);
            // Registers the entry block writes before it reads them need no
            // load (also right for jumps back to the region start: that
            // code writes them first just the same).
            let mut decided = 0u32;
            let mut skip = 0u32;
            for &(_, _, ref insn) in &region[0] {
                let (mut reads, mut writes) = (0u32, 0u32);
                each_reg(insn, &mut |r, w| {
                    if let Some(i) = reg_index(r) {
                        if w { writes |= 1 << i } else { reads |= 1 << i }
                    }
                });
                skip |= writes & !reads & !decided;
                decided |= reads | writes;
            }
            let cached = (0..32).filter(|&i| t.cache[i].is_some()).fold(0u32, |m, i| m | 1 << i);
            t.load_cached_except(skip & cached & !global_mask());
            let cache = t.cache.map(|r| r.map(|r| r as u8));
            let mut positions = Vec::with_capacity(all.len());
            for (bi, block) in region.iter().enumerate() {
                t.begin_block(block[0].0);
                t.next_block = region.get(bi + 1).map(|b| b[0].0);
                for (i, &(pc, word, insn)) in block.iter().enumerate() {
                    positions.push((t.a.pos() as u32, pc));
                    t.mark_writes(&insn);
                    let ends = t.insn(pc, word, insn, None);
                    if t.unloaded != 0 {
                        each_reg(&insn, &mut |r, w| {
                            if let (true, Some(i)) = (w, reg_index(r)) {
                                t.unloaded &= !(1 << i);
                            }
                        });
                    }
                    clean_after(&insn, &mut t.sclean, &mut t.dclean);
                    if ends {
                        break;
                    }
                    if i + 1 == block.len() {
                        t.exit_last(pc + 4);
                    }
                }
            }
            t.emit_cold();
            t.bind_internal();
            t.epilogue();

            let mut guard = self.cache.lock();
            let inner = &mut *guard;
            if let Some(&b) = inner.blocks.get(&start) {
                self.stats.lost_races += 1;
                return b;
            }
            if self.cache.changes.load(Ordering::Acquire) != changes {
                // Guest code changed while it was being read: read it again.
                continue;
            }
            self.stats.blocks += region.len() as u64;
            self.stats.insns += all.len() as u64;
            self.stats.helper_insns += t.helper;
            let entry = inner.mem.add(&t.a.buf);
            self.cache.used.store(inner.mem.used, Ordering::Relaxed);
            let body = entry + body_off;
            let mut pages: Vec<u64> = positions.iter().map(|&(_, pc)| pc >> 12).collect();
            pages.sort_unstable();
            pages.dedup();
            let map = CodeMap {
                entry,
                end: entry + t.a.buf.len(),
                insns: {
                    let mut p = positions;
                    p.extend(t.tail_positions.iter().copied());
                    p.sort_by_key(|&(o, _)| o);
                    p
                },
                cache,
                start,
                body,
                dead: AtomicBool::new(false),
            };
            let index = self.cache.maps.push(map);
            for p in pages {
                inner.pages.entry(p).or_default().push(index);
            }
            if let Some(dir) = std::env::var_os("NYAN_DUMP") {
                // Developer aid: every block as raw x86 code, named by guest pc.
                let path = std::path::Path::new(&dir).join(format!("{start:x}.bin"));
                let _ = std::fs::write(path, &t.a.buf);
            }
            inner.blocks.insert(start, (entry, body));
            // Jumps from this block to blocks that exist; the rest wait.
            for (off, target) in t.links {
                let field = entry + off;
                match inner.blocks.get(&target) {
                    Some(&(_, b)) => unsafe { patch(field, b) },
                    None => inner.pending.entry(target).or_default().push(field),
                }
            }
            // Jumps from earlier blocks to this one.
            if let Some(fields) = inner.pending.remove(&start) {
                for field in fields {
                    unsafe { patch(field, body) };
                }
            }
            return (entry, body);
        }
    }
}

/// Most instructions in one region.
const MAX_REGION: usize = 512;

/// The blocks reachable from `start` through direct jumps and conditional
/// branches (not calls), translated as one unit: jumps between them stay
/// inside the translated code and keep the guest registers in x86 registers.
/// The first block starts at `start`; a block ends at a branch, before
/// another block's start, or at MAX_BLOCK.
/// Small functions translated into their caller's region: a BL to one sets
/// x30 and jumps on inside the region, and the callee's RETs go to the
/// instruction after the BL when x30 still holds its address (else a normal
/// return). The callee's registers then stay in host registers.
#[derive(Default, Clone, Debug)]
struct Inline {
    /// BL at pc -> the callee's start.
    calls: Vec<(u64, u64)>,
    /// RET at pc -> the expected return address (also a block of the region).
    rets: Vec<(u64, u64)>,
}

impl Inline {
    fn call(&self, pc: u64) -> Option<u64> {
        self.calls.iter().find(|c| c.0 == pc).map(|c| c.1)
    }
    fn ret(&self, pc: u64) -> Option<u64> {
        self.rets.iter().find(|r| r.0 == pc).map(|r| r.1)
    }
}

/// Inlining of small functions (developer switch NYAN_INLINE=0 turns it
/// off). Azur Lane's lobby: about 2 % less CPU on the main thread.
fn inlining() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NYAN_INLINE").is_none_or(|v| v != "0"))
}

/// Largest function (instructions reachable by direct branches) inlined.
const INLINE_MAX: usize = 24;

/// Instructions of the function at `t` reachable by its direct branches,
/// if at most INLINE_MAX and it returns with RET. Not for functions with an
/// indirect branch (a PLT stub's BR x17, tail calls): their callee would
/// return past the inlined call, missing the CPU's return prediction.
fn callee_size(t: u64) -> Option<usize> {
    let mut starts = vec![t];
    let mut seen: Vec<u64> = Vec::new();
    let mut rets = 0;
    let mut i = 0;
    while i < starts.len() {
        let mut pc = starts[i];
        loop {
            if seen.contains(&pc) {
                break;
            }
            seen.push(pc);
            if seen.len() > INLINE_MAX {
                return None;
            }
            let insn = decode(unsafe { (pc as *const u32).read() });
            match insn {
                Insn::BranchReg { rn: Reg::X(30), link: false } => rets += 1,
                Insn::BranchReg { .. } | Insn::IcInvalidate { .. } | Insn::Undefined(_) => return None,
                _ => {}
            }
            let targets: Vec<u64> = match insn {
                Insn::B { offset, link: false } => vec![pc.wrapping_add(offset as u64)],
                Insn::BCond { offset, .. } | Insn::Cbz { offset, .. } | Insn::Tbz { offset, .. } => {
                    vec![pc + 4, pc.wrapping_add(offset as u64)]
                }
                _ => vec![],
            };
            for x in targets {
                if x.abs_diff(t) >= 0x1000 {
                    return None; // a tail call or a far jump
                }
                if !starts.contains(&x) {
                    starts.push(x);
                }
            }
            if ends_block(&insn) {
                break;
            }
            pc += 4;
        }
        i += 1;
    }
    (rets > 0).then_some(seen.len())
}

fn discover(start: u64) -> (Vec<Vec<(u64, u32, Insn)>>, Inline) {
    // (pc, the address branches stay near, return address if inside an
    // inlined callee).
    let mut starts: Vec<(u64, u64, Option<u64>)> = vec![(start, start, None)];
    let has = |starts: &Vec<(u64, u64, Option<u64>)>, pc: u64| starts.iter().any(|s| s.0 == pc);
    let mut blocks: Vec<Vec<(u64, u32, Insn)>> = Vec::new();
    let mut inline = Inline::default();
    let mut total = 0;
    let mut i = 0;
    while i < starts.len() {
        let (mut pc, anchor, ctx) = starts[i];
        let mut block = Vec::new();
        loop {
            let word = unsafe { (pc as *const u32).read() };
            let insn = decode(word);
            block.push((pc, word, insn));
            let targets: Vec<u64> = match insn {
                Insn::B { offset, link: false } => vec![pc.wrapping_add(offset as u64)],
                Insn::BCond { offset, .. } | Insn::Cbz { offset, .. } | Insn::Tbz { offset, .. } => {
                    vec![pc + 4, pc.wrapping_add(offset as u64)]
                }
                _ => vec![],
            };
            for t in targets {
                // Stay near: far targets are other functions.
                if total + block.len() < MAX_REGION && t.abs_diff(anchor) < 0x4000 && !has(&starts, t) {
                    starts.push((t, anchor, ctx));
                }
            }
            match (insn, ctx) {
                (Insn::BranchReg { rn: Reg::X(30), link: false }, Some(ret)) => inline.rets.push((pc, ret)),
                (Insn::B { offset, link: true }, None) if inlining() => {
                    let t = pc.wrapping_add(offset as u64);
                    if t != start
                        && !has(&starts, t)
                        && inline.calls.iter().all(|c| c.1 != t)
                        && callee_size(t).is_some_and(|n| total + block.len() + n + 1 < MAX_REGION)
                    {
                        if std::env::var_os("NYAN_TRACE_INLINE").is_some() {
                            eprintln!("nyan: inline call at {pc:#x} to {t:#x}");
                        }
                        inline.calls.push((pc, t));
                        starts.push((t, t, Some(pc + 4)));
                        if !has(&starts, pc + 4) {
                            starts.push((pc + 4, anchor, ctx));
                        }
                    }
                }
                _ => {}
            }
            if ends_block(&insn) || block.len() == MAX_BLOCK || has(&starts, pc + 4) {
                break;
            }
            pc += 4;
        }
        total += block.len();
        blocks.push(block);
        i += 1;
    }
    (blocks, inline)
}

/// The region-internal ways on from the end of a block (`last` its last
/// instruction): direct branches, fall-through, inlined calls and returns.
fn block_targets(pc: u64, insn: Insn, inline: &Inline) -> Vec<u64> {
    match insn {
        Insn::B { offset, link: false } => vec![pc.wrapping_add(offset as u64)],
        Insn::BCond { offset, .. } | Insn::Cbz { offset, .. } | Insn::Tbz { offset, .. } => {
            vec![pc + 4, pc.wrapping_add(offset as u64)]
        }
        Insn::B { link: true, .. } => inline.call(pc).into_iter().collect(),
        Insn::BranchReg { .. } => inline.ret(pc).into_iter().collect(),
        Insn::Svc { .. } | Insn::IcInvalidate { .. } | Insn::Undefined(_) => vec![],
        _ => vec![pc + 4],
    }
}

/// Orders the blocks so that each block's fall-through successor follows it
/// directly where possible (that jump then costs nothing). The first block
/// stays first: it is the region's entry.
fn layout(blocks: Vec<Vec<(u64, u32, Insn)>>, inline: &Inline) -> Vec<Vec<(u64, u32, Insn)>> {
    let falls_through = |b: &Vec<(u64, u32, Insn)>| {
        let (pc, _, insn) = *b.last().unwrap();
        match insn {
            Insn::B { link: true, .. } if inline.call(pc).is_some() => inline.call(pc),
            Insn::BranchReg { .. } if inline.ret(pc).is_some() => inline.ret(pc),
            Insn::B { link: false, .. }
            | Insn::BranchReg { .. }
            | Insn::Svc { .. }
            | Insn::IcInvalidate { .. }
            | Insn::Undefined(_) => None,
            _ => Some(pc + 4),
        }
    };
    let mut placed = vec![false; blocks.len()];
    let mut order = Vec::with_capacity(blocks.len());
    let mut next = Some(0);
    while order.len() < blocks.len() {
        let i = match next {
            Some(i) if !placed[i] => i,
            _ => placed.iter().position(|p| !p).unwrap(),
        };
        placed[i] = true;
        order.push(i);
        next = falls_through(&blocks[i]).and_then(|ft| blocks.iter().position(|b| b[0].0 == ft));
    }
    let mut slots: Vec<Option<Vec<(u64, u32, Insn)>>> = blocks.into_iter().map(Some).collect();
    order.into_iter().map(|i| slots[i].take().unwrap()).collect()
}

fn ends_block(insn: &Insn) -> bool {
    matches!(
        insn,
        Insn::B { .. }
            | Insn::BCond { .. }
            | Insn::Cbz { .. }
            | Insn::Tbz { .. }
            | Insn::BranchReg { .. }
            | Insn::Svc { .. }
            | Insn::IcInvalidate { .. }
            | Insn::Undefined(_)
    )
}

/// The general registers (0-30, 31 = sp) instruction `w` uses, for tools.
pub fn guest_regs(w: u32, f: &mut impl FnMut(u8, bool)) {
    each_reg(&decode(w), &mut |r, written| {
        if let Some(i) = reg_index(r) {
            f(i as u8, written);
        }
    });
}

/// Calls `f(reg, written)` for every register operand.
fn each_reg(insn: &Insn, f: &mut impl FnMut(Reg, bool)) {
    use Insn::*;
    match *insn {
        AddSubImm { rd, rn, .. } | LogicImm { rd, rn, .. } | OneSrc { rd, rn, .. } => {
            f(rn, false);
            f(rd, true);
        }
        AddSubShift { rd, rn, rm, .. }
        | AddSubExt { rd, rn, rm, .. }
        | AddSubCarry { rd, rn, rm, .. }
        | LogicShift { rd, rn, rm, .. }
        | Extr { rd, rn, rm, .. }
        | ShiftVar { rd, rn, rm, .. }
        | Div { rd, rn, rm, .. }
        | MulHigh { rd, rn, rm, .. }
        | CondSel { rd, rn, rm, .. } => {
            f(rn, false);
            f(rm, false);
            f(rd, true);
        }
        MulAdd { rd, rn, rm, ra, .. } | MulLong { rd, rn, rm, ra, .. } => {
            f(rn, false);
            f(rm, false);
            f(ra, false);
            f(rd, true);
        }
        MovWide { rd, op, .. } => {
            if op == MovOp::K {
                f(rd, false);
            }
            f(rd, true);
        }
        Adr { rd, .. } | LoadLiteral { rt: rd, .. } | Mrs { rt: rd, .. } => f(rd, true),
        Bitfield { rd, rn, op, .. } => {
            f(rn, false);
            if op == BfOp::Bfm {
                f(rd, false);
            }
            f(rd, true);
        }
        CondCmp { rn, rhs, .. } => {
            f(rn, false);
            if let CcmpRhs::Reg(r) = rhs {
                f(r, false);
            }
        }
        B { link, .. } => {
            if link {
                f(Reg::X(30), true);
            }
        }
        Cbz { rt, .. } | Tbz { rt, .. } | Msr { rt, .. } => f(rt, false),
        BranchReg { rn, link } => {
            f(rn, false);
            if link {
                f(Reg::X(30), true);
            }
        }
        Mem { op, rt, rn, addr, .. } => {
            f(rn, false);
            if let Addr::Reg { rm, .. } = addr {
                f(rm, false);
            }
            f(rt, op != MemOp::Store);
            if matches!(addr, Addr::Pre(_) | Addr::Post(_)) {
                f(rn, true);
            }
        }
        Pair { op, rt, rt2, rn, addr, .. } => {
            f(rn, false);
            f(rt, op != MemOp::Store);
            f(rt2, op != MemOp::Store);
            if matches!(addr, Addr::Pre(_) | Addr::Post(_)) {
                f(rn, true);
            }
        }
        LoadExcl { rt, rn, .. } => {
            f(rn, false);
            f(rt, true);
        }
        LoadExclPair { rt, rt2, rn, .. } => {
            f(rn, false);
            f(rt, true);
            f(rt2, true);
        }
        StoreExclPair { rs, rt, rt2, rn, .. } => {
            f(rn, false);
            f(rt, false);
            f(rt2, false);
            f(rs, true);
        }
        Cas { rs, rt, rn, .. } => {
            f(rn, false);
            f(rt, false);
            f(rs, false);
            f(rs, true);
        }
        Atomic { rs, rt, rn, .. } => {
            f(rn, false);
            f(rs, false);
            f(rt, true);
        }
        StoreExcl { rs, rt, rn, .. } => {
            f(rn, false);
            f(rt, false);
            f(rs, true);
        }
        AcqRel { store, rt, rn, .. } => {
            f(rn, false);
            f(rt, !store);
        }
        FpMem { rn, addr, .. } | FpPair { rn, addr, .. } => {
            f(rn, false);
            if let Addr::Reg { rm, .. } = addr {
                f(rm, false);
            }
            if matches!(addr, Addr::Pre(_) | Addr::Post(_)) {
                f(rn, true);
            }
        }
        FpToInt { rd, .. } | FmovToGp { rd, .. } | MovToGp { rd, .. } => f(rd, true),
        IntToFp { rn, .. } | FmovFromGp { rn, .. } | DupGp { rn, .. } | InsGp { rn, .. } => f(rn, false),
        IcInvalidate { rt } => f(rt, false),
        Simd(w) => {
            if let Some(fc) = fixed_conv(w) {
                if fc.to_int {
                    f(Reg::zr(fc.rd as u32), true);
                } else {
                    f(Reg::zr(fc.rn as u32), false);
                }
            }
            if let Some(Neon {
                op:
                    NeonOp::Ld1 { post, .. }
                    | NeonOp::LdStN { post, .. }
                    | NeonOp::LdSt3 { post, .. }
                    | NeonOp::LdSt3Small { post, .. }
                    | NeonOp::LdSt1Lane { post, .. }
                    | NeonOp::Ld1R { post, .. },
                rn,
                rm,
                ..
            }) = neon(w)
            {
                let base = if rn == 31 { Reg::Sp } else { Reg::X(rn) };
                f(base, false);
                if post {
                    // Post-index by register rm (31: by the size).
                    let by_reg = rm != 31 && matches!(classify_ldst(w), Some(true));
                    if by_reg {
                        f(Reg::X(rm), false);
                    }
                    f(base, true);
                }
            }
        }
        _ => {}
    }
}

/// For a load / store of multiple structures: Some(true) if it is
/// post-indexed by a register (LD1 ... / LD2 ... with Rm != 31).
fn classify_ldst(w: u32) -> Option<bool> {
    if crate::simd::classify(w)? != crate::simd::Group::LdStMulti {
        return None;
    }
    Some((w >> 23) & 1 == 1 && (w >> 16) & 31 != 31)
}

/// Calls `f(vreg, written)` for every SIMD & FP register operand.
/// An Advanced SIMD instruction the translator emits natively.
#[derive(Clone, Copy, Debug)]
struct Neon {
    op: NeonOp,
    q: bool,
    /// Destination (for LD1/ST1: the first register), sources. For LD1/ST1
    /// `rn` is the base general register (31 = sp).
    rd: u8,
    rn: u8,
    rm: u8,
}

#[derive(Clone, Copy, Debug)]
enum NeonOp {
    /// rd = rn op rm (SSE opcode: 0x58 add, 0x5c sub, 0x59 mul, 0x5e div).
    FpBin { op: u8, dbl: bool },
    /// rd ±= rn * rm, fused (0xb8 vfmadd231, 0xbc vfnmadd231).
    FpFma { op: u8, dbl: bool },
    /// rd = rn op rm[index].
    FpBinElem { op: u8, dbl: bool, index: u8 },
    /// rd ±= rn * rm[index], fused.
    FpFmaElem { op: u8, dbl: bool, index: u8 },
    /// rd = rn op rm with 66 0F `ops`.
    IntBin { ops: &'static [u8] },
    /// EXT: bytes of rm:rn from byte `imm`.
    Ext { imm: u8 },
    /// LD1 / ST1 of `count` consecutive registers (no offset or post-index
    /// by the size).
    Ld1 { count: u8, load: bool, post: bool },
    /// ZIP / UZP / TRN (`op` = the 3-bit opcode), element size log2.
    Permute { op: u8, size: u8 },
    /// REV64 of 16- or 32-bit elements.
    Rev64 { size: u8 },
    /// FRECPS (2 - n*m) / FRSQRTS ((3 - n*m) / 2), fused.
    FpStep { rsqrt: bool, dbl: bool },
    /// FABD: |n - m|.
    FpAbd { dbl: bool },
    /// FABD (scalar): |n - m| in lane 0, the rest of rd zeroed.
    ScalarFabd { dbl: bool },
    /// FMAX / FMIN (A64: +0 above -0; NaN inputs go to the interpreter).
    FpMinMax { max: bool, dbl: bool },
    /// FADDP.
    FpAddPair { dbl: bool },
    /// FCMEQ / FCMGE / FCMGT: cmpps `pred` on (n, m), or (m, n) if `swap`.
    FpCmp { pred: u8, swap: bool, dbl: bool },
    /// FABS / FNEG (bit operations).
    FpAbsNeg { neg: bool, dbl: bool },
    /// NOT (MVN).
    Not,
    /// MLA / MLS: rd ± n * m (16- or 32-bit lanes).
    IntMla { mul: &'static [u8], add: &'static [u8], sub: bool },
    /// DUP (element) into a scalar: lane `index` of rn, zero above.
    ScalarDup { size: u8, index: u8 },
    /// FMUL (scalar, by element).
    ScalarMulElem { dbl: bool, index: u8 },
    /// ADDV: sum of all lanes (8/16/32-bit), wrapping, into a scalar.
    AddV { size: u8 },
    /// NEG / ABS (integer lanes; ABS not for 64-bit lanes).
    IntNegAbs { neg: bool, size: u8 },
    /// USHL by register: per lane, the signed low byte of rm shifts left
    /// (positive) or right (negative); 32- or 64-bit lanes, AVX2.
    Ushl { dbl: bool },
    /// FCMGT / FCMGE / FCMEQ / FCMLE / FCMLT against zero: cmpps `pred` on
    /// (0, n) if `zero_first`, else (n, 0).
    FpCmpZero { pred: u8, zero_first: bool, dbl: bool },
    /// SCVTF / UCVTF (scalar, integer in a SIMD register).
    ScalarScvtf { dbl: bool, unsigned: bool },
    /// XTN / XTN2: the low half of each lane (16, 32 or 64 bits wide).
    Xtn { size: u8 },
    /// SMAXP / SMINP / UMAXP / UMINP of 32-bit lanes (SSE4.1 pmax / pmin).
    MinMaxPair { op: u8 },
    /// LD1 / ST1 of one lane (element size log2, lane), no offset or
    /// post-index by the element size.
    LdSt1Lane { load: bool, esize: u8, index: u8, post: bool },
    /// LD1R: one element loaded into every lane.
    Ld1R { esize: u8, post: bool },
    /// SCVTF (vector, 32-bit lanes): cvtdq2ps, rounded like A64.
    ScvtfV,
    /// FCVTZS (vector, 32-bit lanes): cvttps2dq; lanes x86 marks invalid
    /// (0x80000000: out of range or NaN) go to the interpreter.
    FcvtzsV,
    /// FCVTZU (vector, single precision): float to unsigned, rounding to zero.
    FcvtzuV,
    /// FRECPE / FRSQRTE (vector, single precision): A64's estimate tables,
    /// looked up per lane; lanes whose result is not a normal number (zero,
    /// negative for FRSQRTE, infinity, NaN, subnormal) take the interpreter.
    FpEstimate { rsqrt: bool },
    /// USHLL / SSHLL (also UXTL / SXTL): the low or (Q) high half widened to
    /// lanes twice as wide, then shifted left; `es` the source lane size.
    Shll { signed: bool, es: u8, sh: u8 },
    /// Shift by an immediate, 16-, 32- or 64-bit lanes: SHL, USHR, SSHR, and
    /// USRA / SSRA (shift right, then add to rd).
    ShiftImm { kind: ShiftKind, es: u8, sh: u8 },
    /// TBL with `len` table registers (rn, rn + 1, ... modulo 32).
    Tbl { len: u8 },
    /// UCVTF (vector, 32-bit lanes): both 16-bit halves converted exactly,
    /// then one rounding in the sum.
    UcvtfV,
    /// SCVTF / UCVTF (vector, 64-bit lanes), lane by lane; unsigned values
    /// above i64::MAX take the interpreter.
    Cvtf64 { unsigned: bool },
    /// FADDP (scalar): lane 0 + lane 1.
    ScalarFaddp { dbl: bool },
    /// ADDP (scalar): d[0] + d[1].
    ScalarAddp,
    /// ADDP (vector) of 16-, 32- or 64-bit lanes.
    AddPair { size: u8 },
    /// SSHL by register, 32-bit lanes (AVX2).
    Sshl,
    /// CMEQ / CMGT / CMLT / CMGE / CMLE against zero (`kind` 0..=4).
    CmpZero { kind: u8, size: u8 },
    /// CMHI (unsigned >) / CMHS (unsigned >=).
    CmpUnsigned { hs: bool, size: u8 },
    /// CMGE (signed >=).
    CmGe { size: u8 },
    /// CMTST: (n & m) != 0.
    CmTst { size: u8 },
    /// ORR / BIC (vector, immediate): rd |= imm, or rd &= !imm.
    OrrBicImm { bic: bool, imm: u64 },
    /// FSQRT (`round` None) or FRINTN/M/P/Z/X/I (roundps mode) vector.
    FpUnary { round: Option<u8>, dbl: bool },
    /// FCVTL / FCVTL2: half to single (`half`) or single to double.
    Fcvtl { half: bool },
    /// FCVTN / FCVTN2: single to half (`half`) or double to single.
    Fcvtn { half: bool },
    /// Widening / narrowing three-different ops (`op` the 4-bit opcode:
    /// ADDL, ADDW, SUBL, SUBW, ADDHN, ABAL, SUBHN, ABDL, MLAL, MLSL, MULL;
    /// `round` for RADDHN / RSUBHN), source lane size `size`.
    Widen { op: u8, signed: bool, size: u8 },
    /// CNT (bytes).
    Cnt,
    /// SADDLV / UADDLV of bytes.
    AddLv { signed: bool },
    /// SMAXV / SMINV / UMAXV / UMINV: `ops` the pmax / pmin opcode.
    MinMaxV { ops: &'static [u8], size: u8 },
    /// pshufb by the constant row `row` (REV16 / REV32 / REV64 of bytes ...).
    Shuffle { row: usize },
    /// REV32 of 16-bit lanes.
    Rev32H,
    /// UZP1 / UZP2 / TRN1 / TRN2 of 8- or 16-bit lanes (`op` as Permute).
    PermuteSmall { op: u8, size: u8 },
    /// LD2 / ST2 / LD4 / ST4 (`regs` 2 or 4), lane size `size`.
    LdStN { regs: u8, load: bool, size: u8, post: bool },
    /// FMAXP / FMINP / FMAXNMP / FMINNMP (NaN inputs: the interpreter).
    FpMinMaxPair { max: bool, dbl: bool },
    /// FCVTZS / FCVTZU (vector, 64-bit lanes); out of range or NaN: the interpreter.
    Fcvtz64 { unsigned: bool },
    /// FCVTZS / FCVTZU (scalar, result in a SIMD register).
    ScalarFcvtz { unsigned: bool, dbl: bool },
    /// SABD / UABD (`acc`: SABA / UABA), 8-, 16- or 32-bit lanes.
    Abd { signed: bool, acc: bool, size: u8 },
    /// MUL of bytes.
    MulB,
    /// SRI / SLI: shift, then insert into rd (the bits shifted in kept from rd).
    ShiftInsert { left: bool, es: u8, sh: u8 },
    /// SHRN / RSHRN (2): shift right, narrow to lanes of `es` bits.
    Shrn { es: u8, sh: u8, round: bool },
    /// LD3 / ST3 of 32-bit lanes.
    LdSt3 { load: bool, post: bool },
    /// LD3 / ST3 of 8- or 16-bit lanes (pshufb per block).
    LdSt3Small { load: bool, post: bool, size: u8 },
    /// SQXTN / UQXTN / SQXTUN (2) from 16- or 32-bit lanes (`kind` 0, 1, 2).
    QXtn { kind: u8, size: u8 },
    /// MUL / MLA / MLS by element, 16- or 32-bit lanes (`acc` 0, 1 add, 2 sub).
    MulElem { acc: u8, size: u8, index: u8 },
    /// FMLA / FMLS (scalar, by element).
    ScalarFmaElem { sub: bool, dbl: bool, index: u8 },
    /// SHL / USHR / USRA of bytes.
    ShiftBytes { kind: ShiftKind, sh: u8 },
    /// UQADD / UQSUB of 32-bit lanes.
    UqAddSub32 { sub: bool },
    /// CMEQ / CMGT / CMHI ... (scalar, 64-bit, register): `ops` the compare.
    ScalarCmp { kind: u8 },
    /// PMULL / PMULL2 of 64-bit polynomials (pclmulqdq).
    Pmull,
    /// SADDLP / UADDLP (`acc`: SADALP / UADALP), source lanes `size`.
    AddLp { signed: bool, acc: bool, size: u8 },
    /// RBIT of bytes.
    RbitB,
    /// FRINTA (vector): ties away from zero.
    FrintaV { dbl: bool },
}

/// LDXR / STXR and BFI / BFXIL in native code (developer switch
/// NYAN_INTERP_ATOMICS=1 leaves them to the interpreter, for comparisons).
fn native_atomics() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NYAN_INTERP_ATOMICS").is_none())
}

/// FCVTZS / FCVTZU / SCVTF / UCVTF with fractional bits (scalar, general
/// register): an Advanced SIMD encoding, but a general register on one side.
#[derive(Clone, Copy, Debug)]
struct FixedConv {
    to_int: bool,
    sf: bool,
    dbl: bool,
    unsigned: bool,
    fbits: u32,
    rd: u8,
    rn: u8,
}

fn fixed_conv(w: u32) -> Option<FixedConv> {
    if crate::simd::classify(w)? != crate::simd::Group::FixedConv {
        return None;
    }
    let sf = (w >> 31) & 1 == 1;
    let scale = (w >> 10) & 63;
    if !sf && scale < 32 {
        return None;
    }
    let (to_int, unsigned) = match ((w >> 19) & 3, (w >> 16) & 7) {
        (0, 2) => (false, false),
        (0, 3) => (false, true),
        (3, 0) => (true, false),
        (3, 1) => (true, true),
        _ => return None,
    };
    Some(FixedConv {
        to_int,
        sf,
        dbl: (w >> 22) & 3 == 1,
        unsigned,
        fbits: 64 - scale,
        rd: (w & 31) as u8,
        rn: ((w >> 5) & 31) as u8,
    })
}

/// Whether the host has AVX2 (per-lane variable shifts).
fn have_avx2() -> bool {
    use std::sync::OnceLock;
    static AVX2: OnceLock<bool> = OnceLock::new();
    *AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"))
}

/// Whether the host has FMA3 (fused multiply-add like A64's FMLA).
fn have_fma() -> bool {
    use std::sync::OnceLock;
    static FMA: OnceLock<bool> = OnceLock::new();
    *FMA.get_or_init(|| std::arch::is_x86_feature_detected!("fma"))
}

/// The native form of SIMD instruction `w`, if there is one.
fn neon(w: u32) -> Option<Neon> {
    use crate::simd::{Group, classify};
    let bit = |i: u32| (w >> i) & 1 == 1;
    let q = bit(30);
    let u = bit(29);
    let (rd, rn, rm) = ((w & 31) as u8, ((w >> 5) & 31) as u8, ((w >> 16) & 31) as u8);
    // Exact in both NaN modes: lanes with a NaN go to the interpreter.
    let fp_ok = true;
    let op = match classify(w)? {
        Group::ThreeSame => {
            let opcode = (w >> 11) & 31;
            let size = (w >> 22) & 3;
            if opcode >= 0b11000 {
                let dbl = size & 1 == 1;
                let hi = size >> 1 == 1;
                if !fp_ok || (dbl && !q) {
                    return None;
                }
                match (u, hi, opcode) {
                    (false, false, 0b11010) => NeonOp::FpBin { op: 0x58, dbl },
                    (false, true, 0b11010) => NeonOp::FpBin { op: 0x5c, dbl },
                    (true, false, 0b11011) => NeonOp::FpBin { op: 0x59, dbl },
                    (true, false, 0b11111) => NeonOp::FpBin { op: 0x5e, dbl },
                    (false, false, 0b11001) if have_fma() => NeonOp::FpFma { op: 0xb8, dbl },
                    (false, true, 0b11001) if have_fma() => NeonOp::FpFma { op: 0xbc, dbl },
                    (false, false, 0b11111) if have_fma() => NeonOp::FpStep { rsqrt: false, dbl },
                    (false, true, 0b11111) if have_fma() => NeonOp::FpStep { rsqrt: true, dbl },
                    (true, true, 0b11010) => NeonOp::FpAbd { dbl },
                    (false, false, 0b11110) => NeonOp::FpMinMax { max: true, dbl },
                    (false, true, 0b11110) => NeonOp::FpMinMax { max: false, dbl },
                    (true, false, 0b11010) => NeonOp::FpAddPair { dbl },
                    // FMAXNM / FMINNM equal FMAX / FMIN without NaNs (those
                    // take the interpreter).
                    (false, _, 0b11000) => NeonOp::FpMinMax { max: !hi, dbl },
                    (true, _, 0b11000 | 0b11110) => NeonOp::FpMinMaxPair { max: !hi, dbl },
                    (false, false, 0b11100) => NeonOp::FpCmp { pred: 0, swap: false, dbl },
                    (true, false, 0b11100) => NeonOp::FpCmp { pred: 2, swap: true, dbl },
                    (true, true, 0b11100) => NeonOp::FpCmp { pred: 1, swap: true, dbl },
                    _ => return None,
                }
            } else {
                if size == 3 && !q {
                    return None;
                }
                let ops: &'static [u8] = match (u, opcode, size) {
                    (false, 0b10000, 0) => &[0xfc], // add
                    (false, 0b10000, 1) => &[0xfd],
                    (false, 0b10000, 2) => &[0xfe],
                    (false, 0b10000, 3) => &[0xd4],
                    (true, 0b10000, 0) => &[0xf8], // sub
                    (true, 0b10000, 1) => &[0xf9],
                    (true, 0b10000, 2) => &[0xfa],
                    (true, 0b10000, 3) => &[0xfb],
                    (false, 0b10011, 1) => &[0xd5],       // mul .8h
                    (false, 0b10011, 2) => &[0x38, 0x40], // mul .4s
                    (true, 0b10001, 0) => &[0x74],        // cmeq
                    (true, 0b10001, 1) => &[0x75],
                    (true, 0b10001, 2) => &[0x76],
                    (true, 0b10001, 3) => &[0x38, 0x29],
                    (false, 0b00110, 0) => &[0x64], // cmgt (signed)
                    (false, 0b00110, 1) => &[0x65],
                    (false, 0b00110, 2) => &[0x66],
                    (false, 0b00110, 3) => &[0x38, 0x37],
                    (false, 0b01100, 0) => &[0x38, 0x3c], // smax
                    (false, 0b01100, 1) => &[0xee],
                    (false, 0b01100, 2) => &[0x38, 0x3d],
                    (true, 0b01100, 0) => &[0xde], // umax
                    (true, 0b01100, 1) => &[0x38, 0x3e],
                    (true, 0b01100, 2) => &[0x38, 0x3f],
                    (false, 0b01101, 0) => &[0x38, 0x38], // smin
                    (false, 0b01101, 1) => &[0xea],
                    (false, 0b01101, 2) => &[0x38, 0x39],
                    (true, 0b01101, 0) => &[0xda], // umin
                    (true, 0b01101, 1) => &[0x38, 0x3a],
                    (true, 0b01101, 2) => &[0x38, 0x3b],
                    (false, 0b00001, 0) => &[0xec], // sqadd
                    (false, 0b00001, 1) => &[0xed],
                    (true, 0b00001, 0) => &[0xdc], // uqadd
                    (true, 0b00001, 1) => &[0xdd],
                    (false, 0b00101, 0) => &[0xe8], // sqsub
                    (false, 0b00101, 1) => &[0xe9],
                    (true, 0b00101, 0) => &[0xd8], // uqsub
                    (true, 0b00101, 1) => &[0xd9],
                    (true, 0b00001 | 0b00101, 2) => {
                        return Some(Neon { op: NeonOp::UqAddSub32 { sub: opcode == 0b00101 }, q, rd, rn, rm });
                    }
                    (true, 0b00010, 0) => &[0xe0], // urhadd
                    (true, 0b00010, 1) => &[0xe3],
                    (true, 0b00110 | 0b00111, _) => {
                        return Some(Neon { op: NeonOp::CmpUnsigned { hs: opcode & 1 == 1, size: size as u8 }, q, rd, rn, rm });
                    }
                    (false, 0b00111, _) => {
                        return Some(Neon { op: NeonOp::CmGe { size: size as u8 }, q, rd, rn, rm });
                    }
                    (false, 0b10001, _) => {
                        return Some(Neon { op: NeonOp::CmTst { size: size as u8 }, q, rd, rn, rm });
                    }
                    (_, 0b01110 | 0b01111, 0..=2) => {
                        return Some(Neon { op: NeonOp::Abd { signed: !u, acc: opcode & 1 == 1, size: size as u8 }, q, rd, rn, rm });
                    }
                    (false, 0b10011, 0) => {
                        return Some(Neon { op: NeonOp::MulB, q, rd, rn, rm });
                    }
                    (false, 0b10111, 1..=3) => {
                        return Some(Neon { op: NeonOp::AddPair { size: size as u8 }, q, rd, rn, rm });
                    }
                    (false, 0b01000, 2) if have_avx2() => {
                        return Some(Neon { op: NeonOp::Sshl, q, rd, rn, rm });
                    }
                    (_, 0b10010, 1) => {
                        return Some(Neon { op: NeonOp::IntMla { mul: &[0xd5], add: &[0xfd], sub: u }, q, rd, rn, rm });
                    }
                    (_, 0b10010, 2) => {
                        return Some(Neon { op: NeonOp::IntMla { mul: &[0x38, 0x40], add: &[0xfe], sub: u }, q, rd, rn, rm });
                    }
                    (true, 0b01000, 2 | 3) if have_avx2() => {
                        return Some(Neon { op: NeonOp::Ushl { dbl: size == 3 }, q, rd, rn, rm });
                    }
                    (_, 0b10100 | 0b10101, 2) => {
                        // pmaxsd 3d, pminsd 39, pmaxud 3f, pminud 3b
                        let op = match (u, opcode == 0b10100) {
                            (false, true) => 0x3d,
                            (false, false) => 0x39,
                            (true, true) => 0x3f,
                            (true, false) => 0x3b,
                        };
                        return Some(Neon { op: NeonOp::MinMaxPair { op }, q, rd, rn, rm });
                    }
                    _ => return None,
                };
                NeonOp::IntBin { ops }
            }
        }
        Group::Indexed if matches!(((w >> 12) & 15, u), (0b1000, false) | (0b0000, true) | (0b0100, true)) => {
            // Integer by element: MUL (U0 1000), MLA (U1 0000), MLS (U1 0100).
            let size = ((w >> 22) & 3) as u8;
            let acc = match ((w >> 12) & 15, u) {
                (0b1000, false) => 0,
                (0b0000, true) => 1,
                (0b0100, true) => 2,
                _ => return None,
            };
            let (h, l, m) = (bit(11) as u8, bit(21) as u8, bit(20) as u8);
            let (index, rm) = match size {
                1 => (h << 2 | l << 1 | m, ((w >> 16) & 15) as u8),
                2 => (h << 1 | l, rm),
                _ => return None,
            };
            return Some(Neon { op: NeonOp::MulElem { acc, size, index }, q, rd, rn, rm });
        }
        Group::Indexed => {
            // FP by element: size 1x, opcode 0001 fmla, 0101 fmls, 1001 fmul (U0).
            if u || !fp_ok || (w >> 23) & 1 == 0 {
                return None;
            }
            let dbl = bit(22);
            let (h, l) = (bit(11) as u8, bit(21) as u8);
            if dbl && (l == 1 || !q) {
                return None;
            }
            let index = if dbl { h } else { h << 1 | l };
            let rm = ((w >> 16) & 31) as u8; // M:Rm for single and double
            let op = match (w >> 12) & 15 {
                0b1001 => NeonOp::FpBinElem { op: 0x59, dbl, index },
                0b0001 if have_fma() => NeonOp::FpFmaElem { op: 0xb8, dbl, index },
                0b0101 if have_fma() => NeonOp::FpFmaElem { op: 0xbc, dbl, index },
                _ => return None,
            };
            return Some(Neon { op, q, rd, rn, rm });
        }
        Group::Permute => {
            let op = ((w >> 12) & 7) as u8;
            let size = ((w >> 22) & 3) as u8;
            let zip = op == 3 || op == 7;
            if size == 3 && !q {
                return None;
            }
            if !zip && (size < 2) {
                return Some(Neon { op: NeonOp::PermuteSmall { op, size }, q, rd, rn, rm });
            }
            NeonOp::Permute { op, size }
        }
        Group::TwoMisc => {
            let size = ((w >> 22) & 3) as u8;
            match ((w >> 12) & 31, u) {
                (0, false) if (1..=2).contains(&size) => NeonOp::Rev64 { size },
                (0b01111, _) if size >= 2 && (size == 2 || q) => NeonOp::FpAbsNeg { neg: u, dbl: size == 3 },
                (0b00101, true) if size == 0 => NeonOp::Not,
                (0b01011, neg) if (size < 3 || (q && neg)) => NeonOp::IntNegAbs { neg, size },
                (0b10010, false) if size < 3 => NeonOp::Xtn { size },
                (0b11101, false) if size == 0 => NeonOp::ScvtfV,
                (0b11011, false) if size == 2 => NeonOp::FcvtzsV,
                (0b11011, true) if size == 2 => NeonOp::FcvtzuV,
                (0b11011, unsigned) if size == 3 && q => NeonOp::Fcvtz64 { unsigned },
                (0b11101, rsqrt) if size == 2 => NeonOp::FpEstimate { rsqrt },
                (0b11101, true) if size == 0 => NeonOp::UcvtfV,
                (0b11101, unsigned) if size == 1 && q => NeonOp::Cvtf64 { unsigned },
                (0b01000..=0b01010, _) if size < 3 || q => {
                    let kind = match ((w >> 12) & 31, u) {
                        (0b01001, false) => 0, // cmeq
                        (0b01000, false) => 1, // cmgt
                        (0b01010, false) => 2, // cmlt
                        (0b01000, true) => 3,  // cmge
                        (0b01001, true) => 4,  // cmle
                        _ => return None,
                    };
                    NeonOp::CmpZero { kind, size }
                }
                (0b11111, true) if size >= 2 && (size == 2 || q) => NeonOp::FpUnary { round: None, dbl: size == 3 },
                (0b11000, true) if size < 2 && (size == 0 || q) => NeonOp::FrintaV { dbl: size == 1 },
                (0b11000 | 0b11001, _) if (size & 1 == 0 || q) => {
                    let hi = size >> 1 == 1;
                    let round = match ((w >> 12) & 31, u, hi) {
                        (0b11000, false, false) => 0, // frintn
                        (0b11000, false, true) => 2,  // frintp
                        (0b11001, false, false) => 1, // frintm
                        (0b11001, false, true) => 3,  // frintz
                        (0b11001, true, _) => 4,      // frintx / frinti: the current mode
                        _ => return None,             // frinta: ties away
                    };
                    NeonOp::FpUnary { round: Some(round), dbl: size & 1 == 1 }
                }
                (0b00101, false) if size == 0 => NeonOp::Cnt,
                (0b00101, true) if size == 1 => NeonOp::RbitB,
                (0b00010 | 0b00110, unsigned) if size < 3 => NeonOp::AddLp { signed: !unsigned, acc: (w >> 14) & 1 == 1, size },
                (0b10100, false) if size < 2 => NeonOp::QXtn { kind: 0, size }, // sqxtn
                (0b10100, true) if size < 2 => NeonOp::QXtn { kind: 1, size },  // uqxtn
                (0b10010, true) if size < 2 => NeonOp::QXtn { kind: 2, size },  // sqxtun
                (0b10011, true) if size < 3 => NeonOp::Shll { signed: false, es: 8 << size, sh: 8 << size }, // SHLL
                (0b00000, false) if size == 0 => NeonOp::Shuffle { row: K_REV64B },
                (0b00000, true) if size == 0 => NeonOp::Shuffle { row: K_REV32B },
                (0b00000, true) if size == 1 => NeonOp::Rev32H,
                (0b00001, false) if size == 0 => NeonOp::Shuffle { row: K_REV16B },
                (0b10111, false) if size < 2 && (size == 1 || have_f16c()) => NeonOp::Fcvtl { half: size == 0 },
                (0b10110, false) if size < 2 && (size == 1 || have_f16c()) => NeonOp::Fcvtn { half: size == 0 },
                (0b01100..=0b01110, _) if size >= 2 && (size == 2 || q) => {
                    let (pred, zero_first) = match ((w >> 12) & 31, u) {
                        (0b01100, false) => (1, true),  // gt: 0 < n
                        (0b01100, true) => (2, true),   // ge: 0 <= n
                        (0b01101, false) => (0, false), // eq
                        (0b01101, true) => (2, false),  // le: n <= 0
                        (0b01110, false) => (1, false), // lt: n < 0
                        _ => return None,
                    };
                    NeonOp::FpCmpZero { pred, zero_first, dbl: size == 3 }
                }
                _ => return None,
            }
        }
        Group::ScalarCopy => {
            let imm5 = (w >> 16) & 31;
            let size = imm5.trailing_zeros();
            if !(2..=3).contains(&size) || (w >> 11) & 15 != 0 {
                return None;
            }
            NeonOp::ScalarDup { size: size as u8, index: (imm5 >> (size + 1)) as u8 }
        }
        Group::ScalarIndexed => {
            let op = (w >> 12) & 15;
            if u || (w >> 23) & 1 == 0 || !matches!(op, 0b1001 | 0b0001 | 0b0101) {
                return None;
            }
            let dbl = bit(22);
            let (h, l) = (bit(11) as u8, bit(21) as u8);
            if dbl && l == 1 {
                return None;
            }
            let index = if dbl { h } else { h << 1 | l };
            match op {
                0b1001 => NeonOp::ScalarMulElem { dbl, index },
                _ if have_fma() => NeonOp::ScalarFmaElem { sub: op == 0b0101, dbl, index },
                _ => return None,
            }
        }
        Group::AcrossLanes => {
            let size = ((w >> 22) & 3) as u8;
            if size == 3 || (size == 2 && !q) {
                return None;
            }
            match ((w >> 12) & 31, u) {
                (0b11011, false) => NeonOp::AddV { size },
                (0b00011, signed) if size == 0 => NeonOp::AddLv { signed: !signed },
                (0b01010 | 0b11010, _) => {
                    const OPS: [[[&[u8]; 3]; 2]; 2] = [
                        [[&[0x38, 0x3c], &[0xee], &[0x38, 0x3d]], [&[0xde], &[0x38, 0x3e], &[0x38, 0x3f]]], // max: s, u
                        [[&[0x38, 0x38], &[0xea], &[0x38, 0x39]], [&[0xda], &[0x38, 0x3a], &[0x38, 0x3b]]], // min
                    ];
                    let min = (w >> 16) & 1 == 1;
                    NeonOp::MinMaxV { ops: OPS[min as usize][u as usize][size as usize], size }
                }
                _ => return None,
            }
        }
        Group::ThreeDiff => {
            let size = ((w >> 22) & 3) as u8;
            let op = ((w >> 12) & 15) as u8;
            if op == 0b1110 && size == 3 && !u && have_pclmul() {
                return Some(Neon { op: NeonOp::Pmull, q, rd, rn, rm });
            }
            let ok = match op {
                0b0000..=0b0100 | 0b0110 | 0b1000 | 0b1010 | 0b1100 => size < 3,
                0b0101 | 0b0111 => size < 2, // no 64-bit pabs
                _ => false,
            };
            if !ok {
                return None;
            }
            NeonOp::Widen { op, signed: !u, size }
        }
        Group::ScalarThreeSame => {
            // FABD (scalar): U1, size 1x, opcode 11010; 64-bit integer compares.
            let size = (w >> 22) & 3;
            match ((w >> 11) & 31, u) {
                (0b11010, true) if (w >> 23) & 1 == 1 => NeonOp::ScalarFabd { dbl: bit(22) },
                (0b10001, true) if size == 3 => NeonOp::ScalarCmp { kind: 0 },  // cmeq
                (0b00110, false) if size == 3 => NeonOp::ScalarCmp { kind: 1 }, // cmgt
                (0b00111, false) if size == 3 => NeonOp::ScalarCmp { kind: 2 }, // cmge
                (0b00110, true) if size == 3 => NeonOp::ScalarCmp { kind: 3 },  // cmhi
                (0b00111, true) if size == 3 => NeonOp::ScalarCmp { kind: 4 },  // cmhs
                (0b10001, false) if size == 3 => NeonOp::ScalarCmp { kind: 5 }, // cmtst
                _ => return None,
            }
        }
        Group::ScalarTwoMisc => {
            // SCVTF / UCVTF (integer in a SIMD register): size 0x, opcode 11101;
            // FCVTZS / FCVTZU: size 1x, opcode 11011.
            match ((w >> 12) & 31, (w >> 23) & 1) {
                (0b11101, 0) => NeonOp::ScalarScvtf { dbl: bit(22), unsigned: u },
                (0b11011, 1) => NeonOp::ScalarFcvtz { unsigned: u, dbl: bit(22) },
                _ => return None,
            }
        }
        Group::ScalarPairwise => {
            let size = (w >> 22) & 3;
            match ((w >> 12) & 31, u) {
                (0b01101, true) if size < 2 => NeonOp::ScalarFaddp { dbl: size == 1 },
                (0b11011, false) if size == 3 => NeonOp::ScalarAddp,
                _ => return None,
            }
        }
        Group::Table => {
            if (w >> 12) & 1 != 0 {
                return None; // TBX
            }
            NeonOp::Tbl { len: ((w >> 13) & 3) as u8 + 1 }
        }
        Group::OrrBicImm => {
            let cmode = (w >> 12) & 15;
            let imm8 = (((w >> 16) & 7) << 5 | (w >> 5) & 31) as u64;
            let rep32 = |v: u64| v | v << 32;
            let rep16 = |v: u64| v | v << 16 | v << 32 | v << 48;
            let imm = match cmode >> 1 {
                0 => rep32(imm8),
                1 => rep32(imm8 << 8),
                2 => rep32(imm8 << 16),
                3 => rep32(imm8 << 24),
                4 => rep16(imm8),
                5 => rep16(imm8 << 8),
                _ => return None,
            };
            NeonOp::OrrBicImm { bic: u, imm }
        }
        Group::Extract => {
            let imm = ((w >> 11) & 15) as u8;
            if (w >> 22) & 3 != 0 || (!q && imm >= 8) {
                return None;
            }
            NeonOp::Ext { imm }
        }
        Group::LdStSingle => {
            let (load, post) = (bit(22), bit(23));
            if bit(21) || (post && rm != 31) || (!post && rm != 0) {
                return None; // LD2-LD4, register post-index: interpreter
            }
            let (s, size, qb) = (((w >> 12) & 1) as u8, ((w >> 10) & 3) as u8, q as u8);
            let (esize, index) = match (w >> 13) & 7 {
                0 => (0, qb << 3 | s << 2 | size),
                2 if size & 1 == 0 => (1, qb << 2 | s << 1 | size >> 1),
                4 if size == 0 => (2, qb << 1 | s),
                4 if size == 1 && s == 0 => (3, qb),
                6 if load && s == 0 => return Some(Neon { op: NeonOp::Ld1R { esize: size, post }, q, rd, rn, rm }),
                _ => return None, // LD3R and others
            };
            NeonOp::LdSt1Lane { load, esize, index, post }
        }
        Group::ShiftImm if (w >> 11) & 31 == 0b10100 && (w >> 19) & 15 != 0 && (w >> 19) & 15 < 8 => {
            // USHLL / SSHLL: immh picks the source lane size (8, 16 or 32 bits).
            let immh = (w >> 19) & 15;
            let es = match immh {
                1 => 8,
                2..=3 => 16,
                _ => 32,
            };
            let sh = (((w >> 16) & 127) - es) as u8;
            NeonOp::Shll { signed: !u, es: es as u8, sh }
        }
        Group::ShiftImm if !u && matches!((w >> 11) & 31, 0b10000 | 0b10001) => {
            // SHRN / RSHRN: immh picks the narrow lane size.
            let immhb = (w >> 16) & 127;
            let es = match (w >> 19) & 15 {
                1 => 8,
                2..=3 => 16,
                4..=7 => 32,
                _ => return None,
            };
            NeonOp::Shrn { es: es as u8, sh: (2 * es - immhb) as u8, round: (w >> 11) & 1 == 1 }
        }
        Group::ShiftImm => {
            let immh = (w >> 19) & 15;
            let immhb = (w >> 16) & 127;
            let es = match immh {
                0 => return None,
                1 => {
                    // Bytes: 16-bit shifts, then the bits from the neighbour masked off.
                    let kind = match ((w >> 11) & 31, u) {
                        (0b01010, false) => ShiftKind::Shl,
                        (0b00000, true) => ShiftKind::Ushr,
                        (0b00010, true) => ShiftKind::Usra,
                        _ => return None,
                    };
                    let sh = if kind == ShiftKind::Shl { immhb - 8 } else { 16 - immhb };
                    return Some(Neon { op: NeonOp::ShiftBytes { kind, sh: sh as u8 }, q, rd, rn, rm: 0 });
                }
                2..=3 => 16,
                4..=7 => 32,
                _ => 64,
            };
            if es == 64 && !q {
                return None; // reserved
            }
            let right = (2 * es - immhb) as u8; // 1..=es
            let kind = match ((w >> 11) & 31, u) {
                (0b01010, false) => {
                    return Some(Neon { op: NeonOp::ShiftImm { kind: ShiftKind::Shl, es: es as u8, sh: (immhb - es) as u8 }, q, rd, rn, rm: 0 });
                }
                (0b00000, true) => ShiftKind::Ushr,
                (0b00000, false) => ShiftKind::Sshr,
                (0b00010, true) => ShiftKind::Usra,
                (0b00010, false) => ShiftKind::Ssra,
                (0b01000, true) => {
                    return Some(Neon { op: NeonOp::ShiftInsert { left: false, es: es as u8, sh: right }, q, rd, rn, rm: 0 });
                }
                (0b01010, true) => {
                    let left = (immhb - es) as u8;
                    return Some(Neon { op: NeonOp::ShiftInsert { left: true, es: es as u8, sh: left }, q, rd, rn, rm: 0 });
                }
                _ => return None,
            };
            NeonOp::ShiftImm { kind, es: es as u8, sh: right }
        }
        Group::LdStMulti => {
            // Post-index by the size (rm 31) or by register rm.
            let post = bit(23);
            if !post && rm != 0 {
                return None;
            }
            let size = ((w >> 10) & 3) as u8;
            let count = match (w >> 12) & 15 {
                0b0111 => 1,
                0b1010 => 2,
                0b0110 => 3,
                0b0010 => 4,
                0b1000 if size < 3 || q => {
                    return Some(Neon { op: NeonOp::LdStN { regs: 2, load: bit(22), size, post }, q, rd, rn, rm });
                }
                0b0000 if size < 3 || q => {
                    return Some(Neon { op: NeonOp::LdStN { regs: 4, load: bit(22), size, post }, q, rd, rn, rm });
                }
                0b0100 if size == 2 => {
                    return Some(Neon { op: NeonOp::LdSt3 { load: bit(22), post }, q, rd, rn, rm });
                }
                0b0100 if size < 2 => {
                    return Some(Neon { op: NeonOp::LdSt3Small { load: bit(22), post, size }, q, rd, rn, rm });
                }
                _ => return None, // LD3 / ST3, other LD4 / ST4: interpreter
            };
            NeonOp::Ld1 { count, load: bit(22), post }
        }
        _ => return None,
    };
    Some(Neon { op, q, rd, rn, rm })
}

/// FRSQRTE (single) for a normal positive x: the estimate's fraction bits
/// (<< 15) by (x >> 15) & 0x1ff. Bit 8 is the exponent's lowest bit: even
/// exponents use the estimate of 256 + fraction[22:15], odd ones of
/// 128 + fraction[22:16] (A64 pseudocode). The result exponent is (380 - exp) / 2.
static RSQRTE_TABLE: [u32; 512] = {
    let mut t = [0u32; 512];
    let mut i = 0;
    while i < 512 {
        let m = (i & 0xff) as u64;
        let a = if i < 256 { 256 + m } else { 128 + (m >> 1) };
        t[i] = ((crate::simd::rsqrt_estimate(a) & 0xff) as u32) << 15;
        i += 1;
    }
    t
};

/// FRECPE (single) for a normal x with exponent up to 252: the estimate's
/// fraction bits (<< 15) by fraction[22:15]; result exponent 253 - exp.
static RECPE_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = ((crate::simd::recip_estimate(256 + i as u64) & 0xff) as u32) << 15;
        i += 1;
    }
    t
};

/// The vector shifts by an immediate done natively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShiftKind {
    Shl,
    Ushr,
    Sshr,
    Usra,
    Ssra,
}

/// Guest vector registers a natively translated SIMD instruction uses.
fn neon_vregs(n: &Neon, f: &mut impl FnMut(u8, bool)) {
    match n.op {
        NeonOp::FpFma { .. } | NeonOp::FpFmaElem { .. } => {
            f(n.rd, false);
            f(n.rn, false);
            f(n.rm, false);
            f(n.rd, true);
        }
        NeonOp::Ld1 { count, load, .. } => {
            for i in 0..count {
                f((n.rd + i) & 31, load);
            }
        }
        NeonOp::LdStN { regs, load, .. } => {
            for i in 0..regs {
                f((n.rd + i) & 31, load);
            }
        }
        NeonOp::LdSt3 { load, .. } | NeonOp::LdSt3Small { load, .. } => {
            for i in 0..3 {
                f((n.rd + i) & 31, load);
            }
        }
        NeonOp::QXtn { .. } => {
            f(n.rn, false);
            if n.q {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        NeonOp::MulElem { acc, .. } => {
            f(n.rn, false);
            f(n.rm, false);
            if acc != 0 {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        NeonOp::ScalarFmaElem { .. } => {
            f(n.rd, false);
            f(n.rn, false);
            f(n.rm, false);
            f(n.rd, true);
        }
        NeonOp::AddLp { acc, .. } => {
            f(n.rn, false);
            if acc {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        NeonOp::RbitB | NeonOp::FrintaV { .. } => {
            f(n.rn, false);
            f(n.rd, true);
        }
        NeonOp::ShiftBytes { kind, .. } => {
            f(n.rn, false);
            if kind == ShiftKind::Usra {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        NeonOp::Widen { op, .. } => {
            f(n.rn, false);
            f(n.rm, false);
            // MLAL / MLSL / ABAL accumulate; ADDHN2 / SUBHN2 keep the low half.
            if matches!(op, 0b1000 | 0b1010 | 0b0101) || (n.q && matches!(op, 0b0100 | 0b0110)) {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        NeonOp::Abd { acc: true, .. } | NeonOp::ShiftInsert { .. } => {
            f(n.rd, false);
            f(n.rn, false);
            if matches!(n.op, NeonOp::Abd { .. }) {
                f(n.rm, false);
            }
            f(n.rd, true);
        }
        NeonOp::Shrn { .. } => {
            f(n.rn, false);
            if n.q {
                f(n.rd, false); // SHRN2 keeps the low half
            }
            f(n.rd, true);
        }
        NeonOp::Cnt
        | NeonOp::AddLv { .. }
        | NeonOp::MinMaxV { .. }
        | NeonOp::Shuffle { .. }
        | NeonOp::Rev32H
        | NeonOp::Fcvtz64 { .. }
        | NeonOp::ScalarFcvtz { .. } => {
            f(n.rn, false);
            f(n.rd, true);
        }
        NeonOp::LdSt1Lane { load, .. } => {
            f(n.rd, false);
            if load {
                f(n.rd, true);
            }
        }
        NeonOp::Ld1R { .. } => f(n.rd, true),
        NeonOp::Rev64 { .. }
        | NeonOp::FpAbsNeg { .. }
        | NeonOp::Not
        | NeonOp::ScalarDup { .. }
        | NeonOp::AddV { .. }
        | NeonOp::IntNegAbs { .. }
        | NeonOp::FpCmpZero { .. }
        | NeonOp::ScalarScvtf { .. }
        | NeonOp::ScvtfV
        | NeonOp::FcvtzsV
        | NeonOp::FcvtzuV
        | NeonOp::FpEstimate { .. } => {
            f(n.rn, false);
            f(n.rd, true);
        }
        NeonOp::IntMla { .. } => {
            f(n.rd, false);
            f(n.rn, false);
            f(n.rm, false);
            f(n.rd, true);
        }
        NeonOp::Xtn { .. } => {
            f(n.rn, false);
            if n.q {
                f(n.rd, false); // XTN2 keeps the low half
            }
            f(n.rd, true);
        }
        NeonOp::Shll { .. }
        | NeonOp::UcvtfV
        | NeonOp::Cvtf64 { .. }
        | NeonOp::ScalarFaddp { .. }
        | NeonOp::ScalarAddp
        | NeonOp::CmpZero { .. }
        | NeonOp::FpUnary { .. }
        | NeonOp::Fcvtl { .. } => {
            f(n.rn, false);
            f(n.rd, true);
        }
        NeonOp::Tbl { len } => {
            f(n.rm, false);
            for k in 0..len {
                f((n.rn + k) % 32, false);
            }
            f(n.rd, true);
        }
        NeonOp::OrrBicImm { .. } => {
            f(n.rd, false);
            f(n.rd, true);
        }
        NeonOp::Fcvtn { .. } => {
            f(n.rn, false);
            if n.q {
                f(n.rd, false); // FCVTN2 keeps the low half
            }
            f(n.rd, true);
        }
        NeonOp::ShiftImm { kind, .. } => {
            f(n.rn, false);
            if matches!(kind, ShiftKind::Usra | ShiftKind::Ssra) {
                f(n.rd, false);
            }
            f(n.rd, true);
        }
        _ => {
            f(n.rn, false);
            f(n.rm, false);
            f(n.rd, true);
        }
    }
}

fn each_vreg(insn: &Insn, f: &mut impl FnMut(u8, bool)) {
    use Insn::*;
    if let Simd(w) = *insn {
        if let Some(n) = neon(w) {
            neon_vregs(&n, f);
        } else if let Some(fc) = fixed_conv(w) {
            if fc.to_int { f(fc.rn, false) } else { f(fc.rd, true) }
        }
        return;
    }
    match *insn {
        FpMem { load, rt, .. } => f(rt, load),
        FpPair { load, rt, rt2, .. } => {
            f(rt, load);
            f(rt2, load);
        }
        FpLiteral { rt, .. } | FpImm { rd: rt, .. } | IntToFp { rd: rt, .. } | Movi { rd: rt, .. } => f(rt, true),
        DupGp { rd, .. } => f(rd, true),
        Fp1 { rd, rn, .. } | FpCvt { rd, rn, .. } | DupElem { rd, rn, .. } => {
            f(rn, false);
            f(rd, true);
        }
        Fp2 { rd, rn, rm, .. } | FpCsel { rd, rn, rm, .. } => {
            f(rn, false);
            f(rm, false);
            f(rd, true);
        }
        VecLogic { rd, rn, rm, .. } => {
            f(rd, false);
            f(rn, false);
            f(rm, false);
            f(rd, true);
        }
        Fp3 { rd, rn, rm, ra, .. } => {
            f(rn, false);
            f(rm, false);
            f(ra, false);
            f(rd, true);
        }
        FpCmp { rn, rm, .. } => {
            f(rn, false);
            if let Some(m) = rm {
                f(m, false);
            }
        }
        FpCcmp { rn, rm, .. } => {
            f(rn, false);
            f(rm, false);
        }
        FpToInt { rn, .. } | FmovToGp { rn, .. } | MovToGp { rn, .. } => f(rn, false),
        FmovFromGp { rd, .. } | InsGp { rd, .. } => {
            f(rd, false);
            f(rd, true);
        }
        InsElem { rd, rn, .. } => {
            f(rd, false);
            f(rn, false);
            f(rd, true);
        }
        _ => {}
    }
}

/// What a vector-register write leaves above the value: `Single` = bits
/// 32..127 zero, `Double` = bits 64..127 zero, `Full` = nothing known.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Width {
    Single,
    Double,
    Full,
}

/// The vector register an instruction writes, and what it leaves above.
fn vwrite(insn: &Insn) -> Option<(u8, Width)> {
    let w = |dbl: bool| if dbl { Width::Double } else { Width::Single };
    let by_size = |size: u8| match size {
        0..=2 => Width::Single,
        3 => Width::Double,
        _ => Width::Full,
    };
    Some(match *insn {
        Insn::Fp1 { dbl, rd, .. }
        | Insn::Fp2 { dbl, rd, .. }
        | Insn::Fp3 { dbl, rd, .. }
        | Insn::FpCsel { dbl, rd, .. }
        | Insn::FpImm { dbl, rd, .. }
        | Insn::IntToFp { dbl, rd, .. } => (rd, w(dbl)),
        Insn::FpCvt { to_dbl, rd, .. } => (rd, w(to_dbl)),
        Insn::FpMem { size, load: true, rt, .. } | Insn::FpLiteral { size, rt, .. } => (rt, by_size(size)),
        Insn::FmovFromGp { sf, top, rd, .. } => (rd, if top { Width::Full } else { w(sf) }),
        Insn::Movi { q, rd, imm } => (
            rd,
            if imm == 0 || (!q && imm >> 32 == 0) {
                Width::Single
            } else if !q {
                Width::Double
            } else {
                Width::Full
            },
        ),
        Insn::VecLogic { q, rd, .. } | Insn::DupGp { q, rd, .. } | Insn::DupElem { q, rd, .. } => {
            (rd, if q { Width::Full } else { Width::Double })
        }
        Insn::InsGp { rd, .. } | Insn::InsElem { rd, .. } => (rd, Width::Full),
        _ => return None,
    })
}

/// Applies an instruction's vector writes to the clean masks.
fn clean_after(insn: &Insn, s: &mut u32, d: &mut u32) {
    if let Insn::Simd(w) = insn {
        match neon(*w) {
            Some(n) => neon_vregs(&n, &mut |v, written| {
                if written {
                    *s &= !(1 << v);
                    *d &= !(1 << v);
                }
            }),
            // Run by the interpreter; which registers it writes is not tracked.
            None => {
                *s = 0;
                *d = 0;
            }
        }
        return;
    }
    if let Insn::FpPair { size, load: true, rt, rt2, .. } = *insn {
        for r in [rt, rt2] {
            let (cs, cd) = match size {
                2 => (true, true),
                3 => (false, true),
                _ => (false, false),
            };
            *s = if cs { *s | 1 << r } else { *s & !(1 << r) };
            *d = if cd { *d | 1 << r } else { *d & !(1 << r) };
        }
        return;
    }
    if let Some((r, w)) = vwrite(insn) {
        let (cs, cd) = match w {
            Width::Single => (true, true),
            Width::Double => (false, true),
            Width::Full => (false, false),
        };
        *s = if cs { *s | 1 << r } else { *s & !(1 << r) };
        *d = if cd { *d | 1 << r } else { *d & !(1 << r) };
    }
}

/// The region blocks each block can go on to (by index), as the translator
/// links them: branch targets and fall-through.
fn region_succ(region: &[Vec<(u64, u32, Insn)>], inline: &Inline) -> Vec<Vec<usize>> {
    let index = |pc: u64| region.iter().position(|b| b[0].0 == pc);
    region
        .iter()
        .map(|b| {
            let (pc, _, insn) = *b.last().unwrap();
            let targets: Vec<u64> = match insn {
                // An inline SVC goes on at the next instruction.
                Insn::Svc { .. } => vec![pc + 4],
                _ => block_targets(pc, insn, inline),
            };
            targets.into_iter().filter_map(index).collect()
        })
        .collect()
}

/// For each region block: the guest registers (general, vector) that may
/// hold values not yet in the Cpu when it starts. None at the region entry
/// (everything was just loaded), then the union over the ways in.
fn dirty_at_starts(region: &[Vec<(u64, u32, Insn)>], inline: &Inline) -> Vec<(u32, u32)> {
    let succ = region_succ(region, inline);
    let writes: Vec<(u32, u32)> = region
        .iter()
        .map(|b| {
            let (mut g, mut v) = (0u32, 0u32);
            for &(_, _, ref insn) in b {
                each_reg(insn, &mut |r, w| {
                    if let (true, Some(i)) = (w, reg_index(r)) {
                        g |= 1 << i;
                    }
                });
                each_vreg(insn, &mut |x, w| {
                    if w {
                        v |= 1 << x;
                    }
                });
                if let Insn::Simd(w) = insn {
                    if neon(*w).is_none() {
                        // Interpreted: which vector registers it writes is not
                        // tracked (the helper reloads them all anyway).
                        v = u32::MAX;
                    }
                }
            }
            (g, v)
        })
        .collect();
    let mut ins = vec![(0u32, 0u32); region.len()];
    loop {
        let mut changed = false;
        for b in 0..region.len() {
            let out = (ins[b].0 | writes[b].0, ins[b].1 | writes[b].1);
            for &t in &succ[b] {
                let new = (ins[t].0 | out.0, ins[t].1 | out.1);
                if new != ins[t] {
                    ins[t] = new;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    ins
}

/// For each region block: which vector registers are known clean (above a
/// single / above a double) when the block starts, by a fixed point over
/// the region's internal jumps. The region entry knows nothing.
fn clean_at_starts(region: &[Vec<(u64, u32, Insn)>], inline: &Inline) -> Vec<(u32, u32)> {
    let index = |pc: u64| region.iter().position(|b| b[0].0 == pc);
    let mut succ: Vec<Vec<usize>> = Vec::new();
    for b in region {
        let (pc, _, insn) = *b.last().unwrap();
        let targets = block_targets(pc, insn, inline);
        succ.push(targets.into_iter().filter_map(index).collect());
    }
    let n = region.len();
    let mut ins = vec![(u32::MAX, u32::MAX); n];
    ins[0] = (0, 0);
    loop {
        let mut changed = false;
        for b in 0..n {
            let (mut s, mut d) = ins[b];
            for &(_, _, ref insn) in &region[b] {
                clean_after(insn, &mut s, &mut d);
            }
            for &t in &succ[b] {
                let new = (ins[t].0 & s, ins[t].1 & d);
                let new = if t == 0 { (0, 0) } else { new };
                if new != ins[t] {
                    ins[t] = new;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    ins
}

fn reg_index(r: Reg) -> Option<usize> {
    match r {
        Reg::X(n) => Some(n as usize),
        Reg::Sp => Some(31),
        Reg::Zr => None,
    }
}

/// Does `insn` read the flags?
fn reads_flags(insn: &Insn) -> bool {
    match *insn {
        Insn::BCond { cond, .. } | Insn::CondSel { cond, .. } | Insn::FpCsel { cond, .. } => cond < 14,
        Insn::CondCmp { .. } | Insn::FpCcmp { .. } | Insn::AddSubCarry { .. } | Insn::Undefined(_) => true,
        Insn::Mrs { reg, .. } => reg == SysReg::Nzcv,
        _ => false,
    }
}

/// Does `insn` set all flags without reading them?
fn writes_flags(insn: &Insn) -> bool {
    match *insn {
        Insn::AddSubImm { flags, .. } | Insn::AddSubShift { flags, .. } | Insn::AddSubExt { flags, .. } => flags,
        Insn::LogicImm { op, .. } | Insn::LogicShift { op, .. } => op == LogicOp::Ands,
        Insn::Msr { reg, .. } => reg == SysReg::Nzcv,
        Insn::FpCmp { .. } => true,
        _ => false,
    }
}

/// Might the code at `pc` read the flags before setting them? Looks ahead a
/// little; calls and returns end the search (the ABI does not keep flags
/// across them). Unsure means yes.
fn flags_live(pc: u64, depth: u32) -> bool {
    let mut pc = pc;
    for i in 0..32 {
        if i > 0 && pc & 0xfff == 0 {
            return true; // do not walk into a page that may not exist
        }
        let insn = decode(unsafe { (pc as *const u32).read() });
        if reads_flags(&insn) {
            return true;
        }
        if writes_flags(&insn) {
            return false;
        }
        match insn {
            Insn::B { link: true, .. } | Insn::BranchReg { link: true, .. } => return false,
            Insn::BranchReg { rn: Reg::X(30), .. } => return false,
            Insn::B { offset, .. } => {
                return depth == 0 || flags_live(pc.wrapping_add(offset as u64), depth - 1);
            }
            Insn::Cbz { offset, .. } | Insn::Tbz { offset, .. } => {
                return depth == 0
                    || flags_live(pc + 4, depth - 1)
                    || flags_live(pc.wrapping_add(offset as u64), depth - 1);
            }
            Insn::BranchReg { .. } | Insn::Svc { .. } | Insn::IcInvalidate { .. } => return true,
            _ => {}
        }
        pc += 4;
    }
    true
}

/// How the translator treats an instruction around pending flags.
enum Class {
    /// Computes or moves data within the block.
    Plain,
    /// Branches, calls into the interpreter and other block ends.
    Control,
}

fn insn_class(insn: &Insn) -> Class {
    match insn {
        Insn::B { .. }
        | Insn::BCond { .. }
        | Insn::Cbz { .. }
        | Insn::Tbz { .. }
        | Insn::BranchReg { .. }
        | Insn::Svc { .. }
        | Insn::IcInvalidate { .. }
        | Insn::Undefined(_)
        | Insn::Mrs { .. }
        | Insn::Msr { .. }
        | Insn::LoadExcl { .. }
        | Insn::StoreExcl { .. }
        | Insn::LoadExclPair { .. }
        | Insn::StoreExclPair { .. }
        | Insn::Cas { .. }
        | Insn::Atomic { .. }
        | Insn::AddSubCarry { .. } => Class::Control,
        Insn::Simd(w) => match neon(*w) {
            // Without A64-exact NaNs these have no interpreter path.
            Some(Neon { op: NeonOp::FpBin { .. } | NeonOp::FpBinElem { .. }, .. }) if !crate::fp::exact_nan() => Class::Plain,
            Some(Neon { op: NeonOp::FpUnary { round, .. }, .. }) if round.is_some() || !crate::fp::exact_nan() => Class::Plain,
            Some(Neon {
                op:
                    NeonOp::FpBin { .. }
                    | NeonOp::FpFma { .. }
                    | NeonOp::FpBinElem { .. }
                    | NeonOp::FpFmaElem { .. }
                    | NeonOp::FpStep { .. }
                    | NeonOp::FpAbd { .. }
                    | NeonOp::ScalarFabd { .. }
                    | NeonOp::FpMinMax { .. }
                    | NeonOp::FpAddPair { .. }
                    | NeonOp::ScalarMulElem { .. }
                    | NeonOp::FcvtzuV
                    | NeonOp::FpEstimate { .. }
                    | NeonOp::Cvtf64 { unsigned: true }
                    | NeonOp::ScalarScvtf { unsigned: true, dbl: true }
                    | NeonOp::ScalarFaddp { .. }
                    | NeonOp::FpUnary { .. }
                    | NeonOp::Fcvtl { .. }
                    | NeonOp::Fcvtn { .. }
                    | NeonOp::FpMinMaxPair { .. }
                    | NeonOp::Fcvtz64 { .. }
                    | NeonOp::ScalarFcvtz { .. }
                    | NeonOp::ScalarFmaElem { .. },
                ..
            }) => Class::Control,
            Some(_) => Class::Plain,
            None => Class::Control,
        },
        Insn::Bitfield { op: BfOp::Bfm, .. } => Class::Control,
        // Fast path plus an interpreter path: flags settled before the split.
        Insn::Fp1 { op: Fp1Op::Sqrt | Fp1Op::Rint(Round::Away), .. }
        | Insn::Fp2 { .. }
        | Insn::Fp3 { .. }
        | Insn::FpToInt { .. }
        | Insn::IntToFp { .. }
        | Insn::DupGp { .. }
        | Insn::DupElem { .. }
        | Insn::InsGp { .. }
        | Insn::InsElem { .. } => Class::Control,
        Insn::OneSrc { op, .. } => match op {
            OneOp::Rev64 | OneOp::Clz | OneOp::Rbit | OneOp::Rev32 | OneOp::Rev16 => Class::Plain,
            _ => Class::Control, // interpreter
        },
        _ => Class::Plain,
    }
}

/// What produced the flags that are still only in the x86 flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// ADDS / CMN: x86 CF is A64's C.
    Add,
    /// SUBS / CMP: x86 CF is "borrow", the inverse of A64's C.
    Sub,
    /// ANDS / TST: C and V are 0, as x86 leaves CF and OF.
    Logic,
    /// FCMP: x86 ucomiss (ZF, PF, CF).
    Fp,
}

/// The x86 condition equal to A64 `cond` on flags of `kind`, if there is one.
fn x86_cc(cond: u8, kind: Kind) -> Option<Cc> {
    if kind == Kind::Fp {
        // After ucomiss: unordered ZF=PF=CF=1, less CF=1, equal ZF=1.
        return Some(match cond {
            6 => Cc::P,   // VS: unordered
            7 => Cc::Np,  // VC
            10 => Cc::Ae, // GE: greater or equal
            11 => Cc::B,  // LT: less or unordered
            12 => Cc::A,  // GT: greater
            13 => Cc::Be, // LE: less, equal or unordered
            _ => return None,
        });
    }
    Some(match (cond, kind) {
        (0, _) => Cc::E,
        (1, _) => Cc::Ne,
        (2, Kind::Sub) => Cc::Ae,
        (2, _) => Cc::B,
        (3, Kind::Sub) => Cc::B,
        (3, _) => Cc::Ae,
        (4, _) => Cc::S,
        (5, _) => Cc::Ns,
        (6, _) => Cc::O,
        (7, _) => Cc::No,
        (8, Kind::Sub) => Cc::A,
        (9, Kind::Sub) => Cc::Be,
        (10, _) => Cc::Ge,
        (11, _) => Cc::L,
        (12, _) => Cc::G,
        (13, _) => Cc::Le,
        _ => return None,
    })
}

/// Host registers that hold guest registers within a block. rax, rcx and
/// rdx stay free as scratch; r15 points at the Cpu.
/// Guest registers that may live in the same x86 register in every region,
/// most used first (index 31 = sp; x8 and x0 about one use per four
/// instructions, then sp, x30, x19, x1, x20; measured on il2cpp and Unity
/// code). The first `global_count()` of them are loaded when translated code
/// is entered from the dispatcher and stored when it returns to it (and
/// around interpreter calls), not at every change between regions: in
/// call-heavy code those changes are the most frequent thing there is. The
/// remaining x86 registers hold each region's own most used registers
/// (loaded on entry to the region, written back when leaving it), which
/// loops need.
const GLOBAL_ORDER: [usize; 7] = [8, 0, 31, 30, 19, 1, 20];

/// x86 registers for guest registers: global ones take them from the front.
const ALL_CACHE_REGS: [R; 11] = [R::Rbx, R::Rbp, R::R12, R::R13, R::R14, R::Rsi, R::Rdi, R::R8, R::R9, R::R10, R::R11];

/// How many global registers (developer switch NYAN_GLOBALS=<n>, 0-7).
fn global_count() -> usize {
    use std::sync::OnceLock;
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("NYAN_GLOBALS").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_GLOBALS).min(GLOBAL_ORDER.len())
    })
}

/// Off by default: in Azur Lane (title screen, three runs each) 4 globals
/// gave no measurable gain (UnityMain 22.3 % vs 20.8 % CPU), and 7 made the
/// loop benchmarks slower (more registers to store around helper calls).
const DEFAULT_GLOBALS: usize = 0;

/// The global registers in effect: (guest index, x86 register).
fn globals() -> &'static [(usize, R)] {
    use std::sync::OnceLock;
    static G: OnceLock<Vec<(usize, R)>> = OnceLock::new();
    G.get_or_init(|| GLOBAL_ORDER.iter().copied().zip(ALL_CACHE_REGS.iter().copied()).take(global_count()).collect())
}

/// x86 registers left for the regions' own registers.
fn cache_regs() -> &'static [R] {
    &ALL_CACHE_REGS[global_count()..]
}

fn global_mask() -> u32 {
    globals().iter().fold(0, |m, &(i, _)| m | 1 << i)
}

/// xmm registers that hold guest vector registers within a block; xmm0 and
/// xmm1 stay free as scratch.
const VCACHE: [u8; 14] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

struct Translator {
    a: Asm,
    /// xmm register of each guest vector register cached in this region.
    vcache: [Option<u8>; 32],
    /// Cached vector registers the region writes.
    vdirty: u32,
    /// Vector registers known zero above a single / above a double here.
    sclean: u32,
    dclean: u32,
    /// The same at each block start: (pc, single, double).
    clean_in: Vec<(u64, u32, u32)>,
    /// Vector registers the current instruction reads besides its first operand.
    other_vreads: u32,
    /// Jumps to the epilogue.
    exits: Vec<Fixup>,
    /// Jumps to the epilogue past its stores of the global registers.
    exits_mem: Vec<Fixup>,
    /// Direct jumps to other blocks: (offset of the rel32 field, guest pc).
    links: Vec<(usize, u64)>,
    /// Lookup table size - 1.
    slot_mask: usize,
    helper: u64,
    /// Host register of each guest register (x0..x30, sp) cached in this block.
    cache: [Option<R>; 32],
    /// Cached guest registers the block writes (bit = index).
    dirty: u32,
    /// Flags still only in the x86 flags.
    pending: Option<Kind>,
    /// Flags kept in cpu.flag_save (lahf + seto) while an instruction that
    /// destroys the x86 flags ran.
    saved: Option<Kind>,
    /// The instruction that set the current flags, if running it again gives
    /// them back (CMP / CMN with an immediate): pc, word, instruction, the
    /// guest registers it reads. Cleared when one of those is written.
    flag_src: Option<(u64, u32, Insn, u32)>,
    /// `saved` is not in cpu.flag_save: restoring runs this compare again
    /// (2 instructions instead of lahf / seto / store and load / add / sahf).
    replay: Option<(u64, u32, Insn)>,
    /// Guest pcs of the region's blocks, and their code positions once emitted.
    labels: Vec<(u64, Option<usize>)>,
    /// Jumps between the region's blocks, bound at the end.
    internal: Vec<(Fixup, u64)>,
    /// Guest pc of the block emitted after the current one.
    next_block: Option<u64>,
    /// Out-of-line code emitted at the region's end: the jumps to bind there
    /// and what follows them.
    cold: Vec<(Vec<Fixup>, Cold)>,
    /// Small blocks ending in B.cond, by start pc: a block that reaches one
    /// with its flags still in x86 form gets a copy of it instead (the flags
    /// would otherwise go through cpu.nzcv), see `exit_last`.
    tails: HashMap<u64, Vec<(u64, u32, Insn)>>,
    /// Inside such a copy (no copies within copies).
    in_tail: bool,
    /// (code offset, guest pc) of the instructions of the copies.
    tail_positions: Vec<(u32, u64)>,
    /// Cached registers the region entry did not load because the entry
    /// block writes them before reading them (bit = index), until that
    /// write: write-backs leave them out (the Cpu holds their value).
    unloaded: u32,
    /// Registers (general, vector) that may differ from the Cpu here; a
    /// write-back stores only these.
    dirty_now: u32,
    vdirty_now: u32,
    /// The same at each block start: (pc, general, vector).
    dirty_in: Vec<(u64, u32, u32)>,
    /// Calls inlined into this region (see `discover`).
    inline: Inline,
}

/// Out-of-line code of a native call: the way to its target.
enum Cold {
    /// Direct jump to the block at this guest pc.
    Link(u64),
    /// Inline lookup of the target in rcx (cpu.pc already set).
    Lookup,
}

use R::*;

impl Translator {
    fn new(_start: u64, code: &[(u64, u32, Insn)], labels: Vec<u64>) -> Translator {
        // Backward branches inside the region mark loops: their registers
        // count more (each enclosing loop multiplies by 8).
        // One loop per header: from the header to its last back edge.
        let mut loops: Vec<(u64, u64)> = Vec::new();
        for &(pc, _, insn) in code {
            let off = match insn {
                Insn::B { offset, link: false } => offset,
                Insn::BCond { offset, .. } | Insn::Cbz { offset, .. } | Insn::Tbz { offset, .. } => offset,
                _ => continue,
            };
            let target = pc.wrapping_add(off as u64);
            if off > 0 || !code.iter().any(|c| c.0 == target) {
                continue;
            }
            match loops.iter_mut().find(|l| l.0 == target) {
                Some(l) => l.1 = l.1.max(pc),
                None => loops.push((target, pc)),
            }
        }
        let mut uses = [0u64; 32];
        let mut written = 0u32;
        for &(pc, _, ref insn) in code {
            let depth = loops.iter().filter(|&&(t, b)| t <= pc && pc <= b).count().min(6) as u32;
            let weight = 8u64.pow(depth);
            each_reg(insn, &mut |r, w| {
                if let Some(i) = reg_index(r) {
                    uses[i] += weight;
                    if w {
                        written |= 1 << i;
                    }
                }
            });
        }
        // A register used only once gains nothing from a cache register: it
        // would be loaded on every entry (and stored on exit) for that one
        // use, also on paths that never reach it. Region entries and exits
        // are frequent in call-heavy code, so only registers used at least
        // twice (any use inside a loop counts 8) are cached.
        let mut order: Vec<usize> = (0..32).filter(|&i| uses[i] >= 2 && global_mask() & (1 << i) == 0).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(uses[i]));
        let mut cache = [None; 32];
        for &(i, h) in globals() {
            cache[i] = Some(h);
        }
        for (&i, &h) in order.iter().zip(cache_regs().iter()) {
            cache[i] = Some(h);
        }
        // Globals are stored on the way out to the dispatcher, not here.
        let dirty = (0..32)
            .filter(|&i| cache[i].is_some() && written & (1 << i) != 0 && global_mask() & (1 << i) == 0)
            .fold(0, |m, i| m | 1 << i);
        // The same for the vector registers.
        let mut vuses = [0u64; 32];
        let mut vwritten = 0u32;
        for &(pc, _, ref insn) in code {
            let depth = loops.iter().filter(|&&(t, b)| t <= pc && pc <= b).count().min(6) as u32;
            let weight = 8u64.pow(depth);
            each_vreg(insn, &mut |v, w| {
                vuses[v as usize] += weight;
                if w {
                    vwritten |= 1 << v;
                }
            });
        }
        let mut vorder: Vec<usize> = (0..32).filter(|&i| vuses[i] >= 2).collect();
        vorder.sort_by_key(|&i| std::cmp::Reverse(vuses[i]));
        let mut vcache = [None; 32];
        for (&i, &x) in vorder.iter().zip(VCACHE.iter()) {
            vcache[i] = Some(x);
        }
        let vdirty = (0..32).filter(|&i| vcache[i].is_some() && vwritten & (1 << i) != 0).fold(0, |m, i| m | 1 << i);
        Translator {
            a: Asm::default(),
            vcache,
            vdirty,
            sclean: 0,
            dclean: 0,
            clean_in: Vec::new(),
            other_vreads: 0,
            exits: Vec::new(),
            exits_mem: Vec::new(),
            links: Vec::new(),
            slot_mask: SLOTS - 1,
            helper: 0,
            cache,
            dirty,
            pending: None,
            saved: None,
            flag_src: None,
            replay: None,
            labels: labels.into_iter().map(|pc| (pc, None)).collect(),
            internal: Vec::new(),
            next_block: None,
            cold: Vec::new(),
            tails: HashMap::new(),
            in_tail: false,
            tail_positions: Vec::new(),
            unloaded: 0,
            dirty_now: u32::MAX,
            vdirty_now: u32::MAX,
            dirty_in: Vec::new(),
            inline: Inline::default(),
        }
    }

    /// A region block starts here; flags arrive in cpu.nzcv.
    fn begin_block(&mut self, pc: u64) {
        self.pending = None;
        self.saved = None;
        self.replay = None;
        self.flag_src = None;
        let (s, d) = self.clean_in.iter().find(|c| c.0 == pc).map_or((0, 0), |c| (c.1, c.2));
        self.sclean = s;
        self.dclean = d;
        let (g, v) = self.dirty_in.iter().find(|c| c.0 == pc).map_or((u32::MAX, u32::MAX), |c| (c.1, c.2));
        self.dirty_now = g;
        self.vdirty_now = v;
        let here = self.a.pos();
        if let Some(l) = self.labels.iter_mut().find(|l| l.0 == pc) {
            l.1 = Some(here);
        }
    }

    /// A native call, with the Cpu current and x30 set: pushes the guest
    /// return address `ret` and calls the target code (the returned jumps,
    /// to bind where the way to the target is emitted); below NATIVE_STACK
    /// it only jumps there. The callee's RET comes back here (see
    /// BranchReg) with the guest registers in the Cpu, and a direct jump
    /// goes on to the region at `ret` (its entry loads what it caches; the
    /// global registers stay where they are).
    fn native_call(&mut self, ret: u64, direct: Option<u64>) -> Vec<Fixup> {
        self.a.alu_rm(Alu::Cmp, true, Rsp, R15, OFF_HOST_LIMIT);
        let plain = self.a.jcc(Cc::B);
        self.a.mov_ri(Rax, ret);
        self.a.push(Rax);
        let call = self.a.call_aligned();
        if let Some(target) = direct {
            // Straight to the target's code once it exists (patched like a
            // jump); until then through the out-of-line way.
            self.links.push((link_offset(call), target));
        }
        // The callee's RET drops the guest return address (ret 8).
        let link = self.a.jmp_aligned();
        self.links.push((link_offset(link), ret));
        self.a.bind(link);
        self.a.mov_ri(Rax, ret);
        self.a.store(3, R15, OFF_PC, Rax);
        self.a.alu_rr(Alu::Xor, false, Rax, Rax);
        let f = self.a.jmp();
        self.exits.push(f);
        vec![plain, call]
    }

    fn emit_cold(&mut self) {
        for (fixups, kind) in std::mem::take(&mut self.cold) {
            for f in fixups {
                self.a.bind(f);
            }
            match kind {
                Cold::Link(target) => {
                    let link = self.a.jmp_aligned();
                    self.links.push((link_offset(link), target));
                    self.a.bind(link);
                    self.a.mov_ri(Rax, target);
                    self.a.store(3, R15, OFF_PC, Rax);
                    self.a.alu_rr(Alu::Xor, false, Rax, Rax);
                    let f = self.a.jmp();
                    self.exits.push(f);
                }
                Cold::Lookup => self.lookup_rcx(),
            }
        }
    }

    /// Jumps to the translated code of the guest address in rcx (cpu.pc
    /// set, the Cpu current): inline lookup in the thread's table, else to
    /// the dispatcher.
    fn lookup_rcx(&mut self) {
        // table[(target >> 2) & mask].pc == target -> its body.
        self.a.mov_rr(true, Rax, Rcx);
        self.a.shift_ri(Sh::Shr, true, Rax, 2);
        self.a.alu_ri(Alu::And, false, Rax, self.slot_mask as i32);
        self.a.shift_ri(Sh::Shl, true, Rax, 5);
        self.a.alu_rm(Alu::Add, true, Rax, R15, OFF_TABLE);
        self.a.alu_rm(Alu::Cmp, true, Rcx, Rax, 0);
        let miss = self.a.jcc(Cc::Ne);
        self.a.jmp_mem(Rax, offset_of!(Slot, body) as i32);
        self.a.bind(miss);
        self.a.alu_rr(Alu::Xor, false, Rax, Rax);
        let f = self.a.jmp();
        self.exits.push(f);
    }

    /// Before translating `insn`: the registers it writes may differ from
    /// the Cpu from now on (marked first, as its own code may write back).
    fn mark_writes(&mut self, insn: &Insn) {
        let (mut g, mut v) = (0u32, 0u32);
        each_reg(insn, &mut |r, w| {
            if let (true, Some(i)) = (w, reg_index(r)) {
                g |= 1 << i;
            }
        });
        each_vreg(insn, &mut |x, w| {
            if w {
                v |= 1 << x;
            }
        });
        self.dirty_now |= g;
        self.vdirty_now |= v;
    }

    fn bind_internal(&mut self) {
        for (f, target) in std::mem::take(&mut self.internal) {
            let pos = self.labels.iter().find(|l| l.0 == target).and_then(|l| l.1).expect("region label");
            self.a.bind_to(f, pos);
        }
    }

    fn prologue(&mut self) {
        for r in [Rbx, Rbp, R12, R13, R14, R15] {
            self.a.push(r);
        }
        // Six pushes plus the return address, then 24 bytes: aligned to 16
        // for helper calls. [rsp + 8] holds -1, the guest return address a
        // RET compares with when no native call is open (never matches).
        self.a.alu_ri(Alu::Sub, true, Rsp, 24);
        self.a.mov_rr(true, R15, Rdi);
        self.a.store(3, R15, OFF_HOST_SP, Rsp);
        self.a.lea(Rax, Rsp, -NATIVE_STACK);
        self.a.store(3, R15, OFF_HOST_LIMIT, Rax);
        self.a.mov_ri(Rax, u64::MAX);
        self.a.store(3, Rsp, 8, Rax);
        self.load_globals();
    }

    fn load_globals(&mut self) {
        for &(i, h) in globals() {
            self.a.load(3, h, R15, Self::slot(i));
        }
    }

    fn store_globals(&mut self) {
        for &(i, h) in globals() {
            self.a.store(3, R15, Self::slot(i), h);
        }
    }

    fn epilogue(&mut self) {
        let here = self.a.pos();
        for f in std::mem::take(&mut self.exits) {
            self.a.bind_to(f, here);
        }
        self.store_globals();
        // Exits where the Cpu already holds every register (an interpreter
        // call that stopped) skip the stores.
        let here = self.a.pos();
        for f in std::mem::take(&mut self.exits_mem) {
            self.a.bind_to(f, here);
        }
        emit_frame_exit(&mut self.a);
    }

    fn slot(i: usize) -> i32 {
        if i == 31 { OFF_SP } else { OFF_X + 8 * i as i32 }
    }

    /// Reloads every cached register from the Cpu (after a helper or host
    /// call). Leaves `unloaded` and `dirty_now` alone: such reloads often sit
    /// on a slow path only, and the state must hold for both paths.
    fn load_cached(&mut self) {
        self.load_regs(0);
    }

    /// The region entry: loads the cached registers but those in `skip` (see
    /// `unloaded`); nothing differs from the Cpu after it.
    fn load_cached_except(&mut self, skip: u32) {
        self.load_regs(skip);
        self.unloaded = skip;
        self.dirty_now = 0;
        self.vdirty_now = 0;
    }

    fn load_regs(&mut self, skip: u32) {
        for i in 0..32 {
            if let Some(h) = self.cache[i] {
                if global_mask() & (1 << i) == 0 && skip & (1 << i) == 0 {
                    self.a.load(3, h, R15, Self::slot(i));
                }
            }
        }

        for i in 0..32 {
            if let Some(x) = self.vcache[i] {
                self.a.movups_load(x, Self::vslot(i as u8));
            }
        }
    }

    fn vslot(v: u8) -> Mem {
        Mem::at(R15, OFF_V + 16 * v as i32)
    }

    /// Cached registers the block changed back into the Cpu.
    fn write_back(&mut self) {
        for i in 0..32 {
            if self.dirty & self.dirty_now & !self.unloaded & (1 << i) != 0 {
                let h = self.cache[i].unwrap();
                self.a.store(3, R15, Self::slot(i), h);
            }
        }
        for i in 0..32 {
            if self.vdirty & self.vdirty_now & (1 << i) != 0 {
                let x = self.vcache[i].unwrap();
                self.a.movups_store(Self::vslot(i as u8), x);
            }
        }
    }

    /// Emits the computation of cpu.nzcv from the x86 flags (uses rax, rcx,
    /// rdx). Leaves `pending` as it is: the caller decides.
    fn emit_flags(&mut self, kind: Kind) {
        if kind == Kind::Fp {
            // idx = ZF<<2 | PF<<1 | CF selects a nibble of a table:
            // 7 unordered -> 0011, 1 less -> 1000, 4 equal -> 0110, 0 greater -> 0010.
            let a = &mut self.a;
            a.pushfq();
            a.pop(Rax);
            a.mov_rr(false, Rcx, Rax);
            a.shift_ri(Sh::Shr, false, Rcx, 4);
            a.alu_ri(Alu::And, false, Rcx, 4);
            a.mov_rr(false, Rdx, Rax);
            a.shift_ri(Sh::Shr, false, Rdx, 1);
            a.alu_ri(Alu::And, false, Rdx, 2);
            a.alu_ri(Alu::And, false, Rax, 1);
            a.alu_rr(Alu::Or, false, Rax, Rcx);
            a.alu_rr(Alu::Or, false, Rax, Rdx);
            a.shift_ri(Sh::Shl, false, Rax, 2);
            a.mov_rr(false, Rcx, Rax);
            a.mov_ri(Rdx, 0x3006_0082);
            a.shift_cl(Sh::Shr, false, Rdx);
            a.alu_ri(Alu::And, false, Rdx, 0xf);
            a.shift_ri(Sh::Shl, false, Rdx, 28);
            a.store(2, R15, OFF_NZCV, Rdx);
            return;
        }
        let a = &mut self.a;
        a.pushfq();
        a.pop(Rax);
        a.mov_rr(false, Rcx, Rax);
        a.shift_ri(Sh::Shl, false, Rcx, 24); // SF (bit 7) -> N, ZF (bit 6) -> Z
        a.alu_ri(Alu::And, false, Rcx, 0xc000_0000u32 as i32);
        a.mov_rr(false, Rdx, Rax);
        a.alu_ri(Alu::And, false, Rdx, 1); // CF
        a.shift_ri(Sh::Shl, false, Rdx, 29);
        if kind == Kind::Sub {
            a.alu_ri(Alu::Xor, false, Rdx, 1 << 29);
        }
        a.alu_rr(Alu::Or, false, Rcx, Rdx);
        a.shift_ri(Sh::Shr, false, Rax, 11); // OF
        a.alu_ri(Alu::And, false, Rax, 1);
        a.shift_ri(Sh::Shl, false, Rax, 28);
        a.alu_rr(Alu::Or, false, Rcx, Rax);
        a.store(2, R15, OFF_NZCV, Rcx);
    }

    /// Makes cpu.nzcv current.
    fn materialize(&mut self) {
        self.restore_flags();
        if let Some(kind) = self.pending.take() {
            self.emit_flags(kind);
        }
    }

    /// Before CBZ/TBZ: pending flags into cpu.nzcv if either target may read
    /// them, else forgotten.
    fn settle_before_test(&mut self, pc: u64, offset: i64) {
        if self.pending.is_some() || self.saved.is_some() {
            if flags_live(pc + 4, 2) || flags_live(pc.wrapping_add(offset as u64), 2) {
                self.materialize();
            } else {
                self.pending = None;
                self.saved = None;
                self.replay = None;
            }
        }
    }

    /// Pending x86 flags into cpu.flag_save (uses rax), or nothing when the
    /// compare that set them can simply run again (see `replay`).
    fn save_flags(&mut self) {
        if let (Some(kind), Some((pc, word, insn, _))) = (self.pending, self.flag_src) {
            self.pending = None;
            self.saved = Some(kind);
            self.replay = Some((pc, word, insn));
            return;
        }
        if let Some(kind) = self.pending.take() {
            self.a.lahf();
            self.a.setcc(Cc::O, Rax);
            self.a.store(1, R15, OFF_FLAG_SAVE, Rax);
            self.saved = Some(kind);
        }
    }

    /// Saved flags back into the x86 flags (uses rax).
    fn restore_flags(&mut self) {
        if let Some((pc, word, insn)) = self.replay.take() {
            // Its sources are unchanged (see `insn`): the same flags again.
            self.saved = None;
            self.insn(pc, word, insn, None);
            return;
        }
        if let Some(kind) = self.saved.take() {
            self.a.load16(Rax, R15, OFF_FLAG_SAVE);
            self.a.add_al(0x7f); // al = 1 (OF was set) overflows: OF = 1
            self.a.sahf();
            self.pending = Some(kind);
        }
    }

    /// Leaves the block: continue at `target`.
    fn exit_to(&mut self, target: u64) {
        if (self.pending.is_some() || self.saved.is_some()) && flags_live(target, 2) {
            // Both paths of a conditional branch come here: do not change the
            // translator's state, only emit.
            let (pending, saved, replay, flag_src) = (self.pending, self.saved, self.replay, self.flag_src);
            self.restore_flags();
            if let Some(kind) = self.pending {
                self.emit_flags(kind);
            }
            self.pending = pending;
            self.saved = saved;
            self.replay = replay;
            self.flag_src = flag_src;
        }
        if self.labels.iter().any(|l| l.0 == target) {
            // Within the region: the registers stay where they are.
            let j = self.a.jmp();
            self.internal.push((j, target));
            return;
        }
        self.write_back();
        // A direct jump to the target's block comes first; until that block
        // exists it jumps to the next instruction, back to the dispatcher.
        let link = self.a.jmp_aligned();
        self.links.push((link_offset(link), target));
        self.a.bind(link);
        self.a.mov_ri(Rax, target);
        self.a.store(3, R15, OFF_PC, Rax);
        self.a.alu_rr(Alu::Xor, false, Rax, Rax);
        let f = self.a.jmp();
        self.exits.push(f);
    }

    fn is_label(&self, pc: u64) -> bool {
        self.labels.iter().any(|l| l.0 == pc)
    }

    /// Must flags be written to cpu.nzcv before going to `target`?
    fn flags_out(&self, target: u64) -> bool {
        (self.pending.is_some() || self.saved.is_some()) && flags_live(target, 2)
    }

    /// The block's last exit: falling into the next block costs nothing.
    fn exit_last(&mut self, target: u64) {
        if self.next_block == Some(target) && self.is_label(target) && !self.flags_out(target) {
            return;
        }
        if !self.in_tail && self.flags_out(target) {
            if let Some(tail) = self.tails.get(&target).cloned() {
                // A copy of the small block at `target` that uses the flags
                // as they are (a loop whose condition block starts at a label).
                self.in_tail = true;
                for (pc, word, insn) in tail {
                    self.tail_positions.push((self.a.pos() as u32, pc));
                    self.mark_writes(&insn);
                    let ends = self.insn(pc, word, insn, None);
                    clean_after(&insn, &mut self.sclean, &mut self.dclean);
                    if ends {
                        break;
                    }
                }
                self.in_tail = false;
                return;
            }
        }
        self.exit_to(target);
    }

    /// Conditional end of a block: to `target` if x86 `cc`, else to `next`.
    fn branch(&mut self, cc: Cc, next: u64, target: u64) {
        if self.is_label(target) && !self.flags_out(target) {
            let j = self.a.jcc(cc);
            self.internal.push((j, target));
            self.exit_last(next);
        } else if self.is_label(next) && !self.flags_out(next) {
            let j = self.a.jcc(cc.not());
            self.internal.push((j, next));
            self.exit_last(target);
        } else {
            let taken = self.a.jcc(cc);
            self.exit_to(next);
            self.a.bind(taken);
            self.exit_last(target);
        }
    }

    /// Leaves the block with status `status` (cpu.pc = `pc`).
    fn exit_status(&mut self, pc: u64, status: u64) {
        self.materialize();
        self.write_back();
        self.a.mov_ri(Rax, pc);
        self.a.store(3, R15, OFF_PC, Rax);
        self.a.mov_ri(Rax, status);
        let f = self.a.jmp();
        self.exits.push(f);
    }

    /// host = guest register. Does not change the x86 flags.
    fn ld(&mut self, h: R, r: Reg) {
        match reg_index(r) {
            None => self.a.mov_ri(h, 0),
            Some(i) => match self.cache[i] {
                Some(c) => self.a.mov_rr(true, h, c),
                None => self.a.load(3, h, R15, Self::slot(i)),
            },
        }
    }

    /// guest register = host (zero-extended from 32 bits unless `sf`).
    /// Never changes `h` (it may be another guest register's cache) and
    /// does not change the x86 flags.
    fn st(&mut self, r: Reg, h: R, sf: bool) {
        let Some(i) = reg_index(r) else { return };
        match (self.cache[i], sf) {
            (Some(c), true) => {
                if c != h {
                    self.a.mov_rr(true, c, h);
                }
            }
            (Some(c), false) => self.a.mov_rr(false, c, h), // 32-bit mov zero-extends
            (None, true) => self.a.store(3, R15, Self::slot(i), h),
            (None, false) if matches!(h, Rax | Rcx | Rdx) => {
                self.a.mov_rr(false, h, h); // a scratch register: zero-extend in place
                self.a.store(3, R15, Self::slot(i), h);
            }
            (None, false) => {
                self.a.store(2, R15, Self::slot(i), h);
                self.a.store_imm32(R15, Self::slot(i) + 4, 0);
            }
        }
    }

    /// The host register caching guest `r`, if any.
    fn host(&self, r: Reg) -> Option<R> {
        reg_index(r).and_then(|i| self.cache[i])
    }

    /// Guest `r` in a host register: its cache register, or loaded into
    /// `scratch`. No flags touched.
    fn src(&mut self, r: Reg, scratch: R) -> R {
        match self.host(r) {
            Some(h) => h,
            None => {
                self.ld(scratch, r);
                scratch
            }
        }
    }

    /// rd = n `op` m with x86 flags as `op` sets them. `m` must not be rax
    /// unless it is `n` (rax is the fallback destination).
    fn binop(&mut self, op: Alu, sf: bool, rd: Reg, n: R, m: R, commutative: bool) {
        match self.host(rd) {
            Some(d) if d == n => self.a.alu_rr(op, sf, d, m),
            Some(d) if d != m => {
                self.a.mov_rr(true, d, n);
                self.a.alu_rr(op, sf, d, m);
            }
            Some(d) if commutative => self.a.alu_rr(op, sf, d, n),
            _ => {
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.alu_rr(op, sf, Rax, m);
                self.st(rd, Rax, sf);
            }
        }
    }

    /// rd = n `op` imm.
    fn binop_imm(&mut self, op: Alu, sf: bool, rd: Reg, n: R, imm: i32) {
        match self.host(rd) {
            Some(d) => {
                if d != n {
                    self.a.mov_rr(true, d, n);
                }
                self.a.alu_ri(op, sf, d, imm);
            }
            None => {
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.alu_ri(op, sf, Rax, imm);
                self.st(rd, Rax, sf);
            }
        }
    }

    /// The second operand of a shifted-register instruction in a host
    /// register (rcx if it had to be shifted or inverted).
    fn shifted(&mut self, sf: bool, rm: Reg, shift: Shift, amount: u8, invert: bool) -> R {
        let m = self.src(rm, Rcx);
        if amount == 0 && !invert {
            return m;
        }
        if m != Rcx {
            self.a.mov_rr(true, Rcx, m);
        }
        if amount > 0 {
            let op = match shift {
                Shift::Lsl => Sh::Shl,
                Shift::Lsr => Sh::Shr,
                Shift::Asr => Sh::Sar,
                Shift::Ror => Sh::Ror,
            };
            self.a.shift_ri(op, sf, Rcx, amount);
        }
        if invert {
            self.a.f7(2, sf, Rcx);
        }
        Rcx
    }

    /// Guest vector `v` in an xmm register: its cache register, or loaded
    /// into `scratch`.
    fn vsrc(&mut self, v: u8, scratch: u8) -> u8 {
        match self.vcache[v as usize] {
            Some(x) => x,
            None => {
                self.a.movups_load(scratch, Self::vslot(v));
                scratch
            }
        }
    }

    /// Is guest vector `v` known zero above a scalar of this precision?
    fn is_clean(&self, v: u8, dbl: bool) -> bool {
        (if dbl { self.dclean } else { self.sclean }) & (1 << v) != 0
    }

    /// Scalar `rd = op(rn, rm)` where x86 takes the bits above the result from
    /// its destination: start from a clean copy of rn, so the result is
    /// exactly A64's (zero above) without zeroing it afterwards.
    fn scalar_op(&mut self, dbl: bool, rd: u8, rn: u8, emit: impl FnOnce(&mut Asm, u8)) {
        let n = self.vsrc(rn, 0);
        let clean = self.is_clean(rn, dbl);
        let d = self.vcache[rd as usize];
        // Where to compute: rd's register, unless it holds another operand
        // that is still needed (the emitter reads its operands after `t` is set).
        let t = match d {
            Some(x) if x == n || !self.vreads_other(rd, rn) => x,
            _ => 0,
        };
        if clean {
            self.a.movaps(t, n);
        } else if dbl {
            self.a.movq_xx(t, n);
        } else {
            self.a.movss_zero_upper(t, n);
        }
        emit(&mut self.a, t);
        match d {
            Some(x) => self.a.movaps(x, t),
            None => self.a.movups_store(Self::vslot(rd), t),
        }
    }

    /// Placeholder set per instruction: other vector operands the emitter of
    /// `scalar_op` reads (besides rn).
    fn vreads_other(&self, rd: u8, _rn: u8) -> bool {
        self.other_vreads & (1 << rd) != 0
    }

    /// Guest vector `v` = all 128 bits of `x`.
    fn vst_full(&mut self, v: u8, x: u8) {
        match self.vcache[v as usize] {
            Some(c) => self.a.movaps(c, x),
            None => self.a.movups_store(Self::vslot(v), x),
        }
    }

    /// Guest vector `v` = the scalar in `x`, the rest of the register zero.
    fn vst_scalar(&mut self, v: u8, x: u8, dbl: bool) {
        let t = self.vcache[v as usize].unwrap_or(1);
        if dbl {
            self.a.movq_xx(t, x);
        } else {
            self.a.movss_zero_upper(t, x);
        }
        if self.vcache[v as usize].is_none() {
            self.a.movups_store(Self::vslot(v), 1);
        }
    }

    /// The xmm register a result for `v` can be built in directly.
    fn vtarget(&self, v: u8) -> u8 {
        self.vcache[v as usize].unwrap_or(0)
    }

    /// After building `v`'s value in `vtarget(v)`: store it if uncached.
    fn vfinish(&mut self, v: u8) {
        if self.vcache[v as usize].is_none() {
            self.a.movups_store(Self::vslot(v), 0);
        }
    }

    /// Fast path / exact path split: if x86 `slow` holds, the interpreter
    /// runs the instruction instead; `fast` emits the rest of the fast path.
    fn with_slow_path(&mut self, slow: Cc, pc: u64, word: u32, fast: impl FnOnce(&mut Self)) {
        let to_slow = self.a.jcc(slow);
        fast(self);
        let done = self.a.jmp();
        self.a.bind(to_slow);
        self.call_helper(pc, word);
        self.a.bind(done);
    }

    /// Translates SIMD & FP instructions; false if it is left to the interpreter.
    fn fp_insn(&mut self, pc: u64, word: u32, insn: Insn) -> bool {
        match insn {
            Insn::FpMem { size, load, rt, rn, addr } => {
                let (m, post) = self.address(rn, addr);
                self.fp_access(size, load, rt, m, 0);
                self.post_index(rn, m, post);
            }
            Insn::FpPair { size, load, rt, rt2, rn, addr } => {
                let (m, post) = self.address(rn, addr);
                self.fp_access(size, load, rt, m, 0);
                self.fp_access(size, load, rt2, Mem { disp: m.disp + (1 << size), ..m }, 1);
                self.post_index(rn, m, post);
            }
            Insn::FpLiteral { size, rt, offset } => {
                self.a.mov_ri(Rcx, pc.wrapping_add(offset as u64));
                self.fp_access(size, true, rt, Mem::at(Rcx, 0), 0);
            }
            Insn::FpImm { dbl, rd, bits } => {
                self.a.mov_ri(Rax, bits);
                let t = self.vtarget(rd);
                self.a.movd_to_xmm(dbl, t, Rax);
                self.vfinish(rd);
            }
            Insn::Movi { q, rd, imm } => {
                let t = self.vtarget(rd);
                if imm == 0 {
                    self.a.sse_logic(0x57, t, t);
                } else {
                    self.a.mov_ri(Rax, imm);
                    self.a.movd_to_xmm(true, t, Rax);
                    if q {
                        self.a.punpcklqdq(t, t);
                    }
                }
                self.vfinish(rd);
            }
            Insn::VecLogic { q, op, rd, rn, rm } if matches!(op, VecLogic::And | VecLogic::Orr | VecLogic::Eor | VecLogic::Bic) => {
                let n = self.vsrc(rn, 0);
                if op == VecLogic::Orr && rn == rm {
                    // MOV (vector)
                    if q {
                        self.vst_full(rd, n);
                    } else {
                        self.a.movq_xx(0, n);
                        self.vst_full(rd, 0);
                    }
                    return true;
                }
                let m = self.vsrc(rm, 1);
                // n may sit in xmm0 and m in xmm1: compute where it is safe.
                let r = if op == VecLogic::Bic {
                    self.a.movaps(1, m);
                    self.a.sse_logic(0x55, 1, n); // !m & n
                    1
                } else {
                    self.a.movaps(0, n);
                    let code = match op {
                        VecLogic::And => 0x54,
                        VecLogic::Orr => 0x56,
                        _ => 0x57,
                    };
                    self.a.sse_logic(code, 0, m);
                    0
                };
                if !q {
                    self.a.movq_xx(r, r);
                }
                self.vst_full(rd, r);
            }
            Insn::VecLogic { q, op, rd, rn, rm } => {
                // BSL / BIT / BIF with the xor trick, ORN as n | !m. Sources are
                // fetched again where a scratch register was reused.
                let r = match op {
                    VecLogic::Bsl => {
                        // d = m ^ ((n ^ m) & d)
                        self.vreg_into(rn, 0);
                        let m = self.vsrc(rm, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, m);
                        let d = self.vsrc(rd, 1);
                        self.a.sse(Some(0x66), &[0xdb], 0, d);
                        let m = self.vsrc(rm, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, m);
                        0
                    }
                    VecLogic::Bit => {
                        // d = d ^ ((n ^ d) & m)
                        self.vreg_into(rn, 0);
                        let d = self.vsrc(rd, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, d);
                        let m = self.vsrc(rm, 1);
                        self.a.sse(Some(0x66), &[0xdb], 0, m);
                        let d = self.vsrc(rd, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, d);
                        0
                    }
                    VecLogic::Bif => {
                        // d = d ^ ((n ^ d) & !m)
                        self.vreg_into(rn, 0);
                        let d = self.vsrc(rd, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, d);
                        let m = self.vsrc(rm, 1);
                        if m != 1 {
                            self.a.movaps(1, m);
                        }
                        self.a.sse(Some(0x66), &[0xdf], 1, 0); // pandn: !m & (n ^ d)
                        let d = self.vsrc(rd, 0);
                        self.a.sse(Some(0x66), &[0xef], 1, d);
                        1
                    }
                    _ => {
                        // ORN: n | !m
                        let m = self.vsrc(rm, 1);
                        if m != 1 {
                            self.a.movaps(1, m);
                        }
                        self.a.sse(Some(0x66), &[0x76], 0, 0); // all ones
                        self.a.sse(Some(0x66), &[0xef], 1, 0);
                        let n = self.vsrc(rn, 0);
                        self.a.sse(Some(0x66), &[0xeb], 1, n);
                        1
                    }
                };
                if !q {
                    self.a.movq_xx(r, r);
                }
                self.vst_full(rd, r);
            }
            Insn::FmovToGp { sf, top, rd, rn } => {
                let n = self.vsrc(rn, 0);
                if top {
                    self.a.pextrq_hi(Rax, n);
                } else {
                    self.a.movd_from_xmm(sf, Rax, n);
                }
                self.st(rd, Rax, true);
            }
            Insn::FmovFromGp { sf, top, rd, rn } => {
                let v = self.src(rn, Rax);
                if top {
                    let d = self.vsrc(rd, 0);
                    self.a.pinsrq_hi(d, v);
                    self.vst_full(rd, d);
                } else {
                    let t = self.vtarget(rd);
                    self.a.movd_to_xmm(sf, t, v);
                    self.vfinish(rd);
                }
            }
            Insn::Fp1 { dbl, op: Fp1Op::Mov, rd, rn } => {
                let n = self.vsrc(rn, 0);
                if self.is_clean(rn, dbl) {
                    self.vst_full(rd, n);
                } else {
                    self.vst_scalar(rd, n, dbl);
                }
            }
            Insn::Fp1 { dbl, op: op @ (Fp1Op::Abs | Fp1Op::Neg), rd, rn } => {
                let n = self.vsrc(rn, 0);
                self.a.movd_from_xmm(dbl, Rax, n);
                let sign = if dbl { 1u64 << 63 } else { 1 << 31 };
                if op == Fp1Op::Abs {
                    self.a.mov_ri(Rcx, !sign & if dbl { u64::MAX } else { 0xffff_ffff });
                    self.a.alu_rr(Alu::And, dbl, Rax, Rcx);
                } else {
                    self.a.mov_ri(Rcx, sign);
                    self.a.alu_rr(Alu::Xor, dbl, Rax, Rcx);
                }
                let t = self.vtarget(rd);
                self.a.movd_to_xmm(dbl, t, Rax);
                self.vfinish(rd);
            }
            Insn::Fp1 { dbl, op: op @ (Fp1Op::Sqrt | Fp1Op::Rint(_)), rd, rn }
                if !(op == Fp1Op::Sqrt && crate::fp::exact_nan()) && op != Fp1Op::Rint(Round::Away) =>
            {
                // sqrtss/roundss t, t: the bits above come from t = clean copy of rn.
                self.scalar_op(dbl, rd, rn, |a, t| match op {
                    Fp1Op::Sqrt => a.sse_scalar(0x51, dbl, t, t),
                    Fp1Op::Rint(r) => {
                        let mode = match r {
                            Round::Down => 1,
                            Round::Up => 2,
                            Round::Zero => 3,
                            _ => 0,
                        };
                        a.round_s(dbl, t, t, mode);
                    }
                    _ => unreachable!(),
                });
            }
            Insn::Fp1 { dbl, op: Fp1Op::Rint(Round::Away), rd, rn } => {
                // t = trunc(n); |n - t| >= 0.5: t + copysign(1, n); else
                // t + copysign(0, n), which keeps t (-0 included). NaNs: interpreter.
                let (t_slot, one_slot) = (Mem::at(R15, OFF_VTMP), Mem::at(R15, OFF_VTMP + 16));
                let (abs, half, one, sign) = if dbl {
                    (0x7fff_ffff_ffff_ffffu64, 0x3fe0_0000_0000_0000u64, 0x3ff0_0000_0000_0000u64, 1u64 << 63)
                } else {
                    (0x7fff_ffff, 0x3f00_0000, 0x3f80_0000, 1 << 31)
                };
                let n = self.vsrc(rn, 0);
                self.a.ucomis(dbl, n, n);
                let nan = self.a.jcc(Cc::P);
                self.a.round_s(dbl, 1, n, 3); // trunc
                self.a.movups_store(t_slot, 1);
                self.vreg_into(rn, 0);
                self.a.sse_scalar(0x5c, dbl, 0, 1); // d = n - t (exact)
                self.a.mov_ri(Rax, abs);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.sse(None, &[0x54], 0, 1); // andps: |d|
                self.a.mov_ri(Rax, half);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.sse_imm(Some(if dbl { 0xf2 } else { 0xf3 }), &[0xc2], 0, 1, 5); // cmpnlt: |d| >= 0.5
                self.a.mov_ri(Rax, one);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.sse(None, &[0x54], 0, 1); // 1.0 or 0
                self.a.movups_store(one_slot, 0);
                self.vreg_into(rn, 0);
                self.a.mov_ri(Rax, sign);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.sse(None, &[0x54], 0, 1); // the sign of n
                self.a.sse_mem(None, &[0x56], 0, one_slot); // orps: +/-1 or +/-0
                self.a.movups_load(1, t_slot);
                self.a.sse_scalar(0x58, dbl, 0, 1);
                self.vst_scalar(rd, 0, dbl);
                let done = self.a.jmp();
                self.a.bind(nan);
                self.call_helper(pc, word);
                self.a.bind(done);
            }
            Insn::Fp1 { dbl, op: op @ (Fp1Op::Sqrt | Fp1Op::Rint(_)), rd, rn } => {
                let n = self.vsrc(rn, 0);
                match op {
                    Fp1Op::Sqrt => self.a.sse_scalar(0x51, dbl, 0, n),
                    Fp1Op::Rint(r) => {
                        let mode = match r {
                            Round::Nearest | Round::Current => 0,
                            Round::Down => 1,
                            Round::Up => 2,
                            Round::Zero => 3,
                            Round::Away => return false,
                        };
                        self.a.round_s(dbl, 0, n, mode);
                    }
                    _ => unreachable!(),
                }
                // FRINT of a NaN quiets it on both; only sqrt's invalid
                // results differ, and only in A64-exact NaN mode.
                if crate::fp::exact_nan() && op == Fp1Op::Sqrt {
                    self.a.ucomis(dbl, 0, 0);
                    self.with_slow_path(Cc::P, pc, word, |t| t.vst_scalar(rd, 0, dbl));
                } else {
                    self.vst_scalar(rd, 0, dbl);
                }
            }
            Insn::Fp3 { dbl, neg_a, neg_p, rd, rn, rm, ra } if have_fma() => {
                // ra' + rn' * rm, fused: vfmadd231 / vfnmadd231 / vfnmsub231 /
                // vfmsub231 (scalar), d = ra.
                let op = match (neg_a, neg_p) {
                    (false, false) => 0xb9,
                    (false, true) => 0xbd,
                    (true, true) => 0xbf,
                    (true, false) => 0xbb,
                };
                self.vreg_into(ra, 0);
                let a = self.vsrc(rn, 1);
                self.fma_with(op, dbl, 0, a, rm);
                // A NaN result: the interpreter picks A64's NaN.
                self.a.ucomis(dbl, 0, 0);
                self.with_slow_path(Cc::P, pc, word, |t| t.vst_scalar(rd, 0, dbl));
            }
            Insn::MovToGp { sf, signed, size, rd, rn, index } => {
                let x = self.vsrc(rn, 0);
                match size {
                    0 => self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x14], x, Rax as u8, index), // pextrb
                    1 => self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x15], x, Rax as u8, index), // pextrw
                    2 => self.a.pextrd(Rax, x, index),
                    _ if index == 0 => self.a.movd_from_xmm(true, Rax, x),
                    _ => self.a.pextrq_hi(Rax, x),
                }
                if signed {
                    self.a.movsx(size, sf, Rax, Rax);
                }
                self.st(rd, Rax, sf);
            }
            Insn::FpCvt { to_dbl, rd, rn } => {
                // NaNs convert alike on both (quieted, payload kept). Built in
                // a zeroed register: the bits above come out zero.
                let n = self.vsrc(rn, 0);
                let t = match self.vcache[rd as usize] {
                    Some(x) if x != n => x,
                    _ => 1,
                };
                self.a.sse_logic(0x57, t, t);
                self.a.sse_scalar(0x5a, !to_dbl, t, n);
                self.vst_full(rd, t);
            }
            Insn::Fp2 { dbl, op, rd, rn, rm } => {
                let code = match op {
                    Fp2Op::Add => 0x58,
                    Fp2Op::Sub => 0x5c,
                    Fp2Op::Mul => 0x59,
                    _ => 0x5e,
                };
                if !crate::fp::exact_nan() && matches!(op, Fp2Op::Add | Fp2Op::Sub | Fp2Op::Mul | Fp2Op::Div) {
                    // x86 NaN rules (see fp.rs): one instruction, no check.
                    let m = self.vsrc(rm, 1);
                    self.other_vreads = 1 << rm;
                    self.scalar_op(dbl, rd, rn, |a, t| a.sse_scalar(code, dbl, t, m));
                    self.other_vreads = 0;
                    return true;
                }
                let n = self.vsrc(rn, 0);
                let m = self.vsrc(rm, 1);
                match op {
                    Fp2Op::Add | Fp2Op::Sub | Fp2Op::Mul | Fp2Op::Div => {
                        self.a.movaps(0, n);
                        self.a.sse_scalar(code, dbl, 0, m);
                        if crate::fp::exact_nan() {
                            // A NaN result: the interpreter picks A64's NaN.
                            self.a.ucomis(dbl, 0, 0);
                            self.with_slow_path(Cc::P, pc, word, |t| t.vst_scalar(rd, 0, dbl));
                        } else {
                            self.vst_scalar(rd, 0, dbl); // x86 NaN rules (see fp.rs)
                        }
                    }
                    Fp2Op::Max | Fp2Op::Min | Fp2Op::MaxNm | Fp2Op::MinNm => {
                        // NaNs go to the interpreter. Equal operands: the
                        // same value, or +0 and -0, where min is -0 (OR of
                        // the bits) and max is +0 (AND).
                        let max = matches!(op, Fp2Op::Max | Fp2Op::MaxNm);
                        self.a.ucomis(dbl, n, m);
                        let nan = self.a.jcc(Cc::P);
                        let equal = self.a.jcc(Cc::E);
                        self.a.movaps(0, n);
                        self.a.sse_scalar(if max { 0x5f } else { 0x5d }, dbl, 0, m);
                        let store = self.a.jmp();
                        self.a.bind(equal);
                        self.a.movaps(0, n);
                        self.a.sse(None, &[if max { 0x54 } else { 0x56 }], 0, m); // andps / orps
                        self.a.bind(store);
                        self.vst_scalar(rd, 0, dbl);
                        let done = self.a.jmp();
                        self.a.bind(nan);
                        self.call_helper(pc, word);
                        self.a.bind(done);
                    }
                    Fp2Op::Nmul => {
                        // -(n * m); a NaN result keeps its sign: the interpreter.
                        self.a.movaps(0, n);
                        self.a.sse_scalar(0x59, dbl, 0, m);
                        self.a.ucomis(dbl, 0, 0);
                        self.with_slow_path(Cc::P, pc, word, |t| {
                            t.a.mov_ri(Rax, if dbl { 1 << 63 } else { 1 << 31 });
                            t.a.movd_to_xmm(true, 1, Rax);
                            t.a.sse_logic(0x57, 0, 1);
                            t.vst_scalar(rd, 0, dbl);
                        });
                    }
                }
            }
            Insn::FpCmp { dbl, rn, rm } => {
                let n = self.vsrc(rn, 0);
                let m = match rm {
                    Some(m) => self.vsrc(m, 1),
                    None => {
                        self.a.sse_logic(0x57, 1, 1);
                        1
                    }
                };
                self.a.ucomis(dbl, n, m);
                self.pending = Some(Kind::Fp);
            }
            Insn::FpCcmp { dbl, rn, rm, nzcv, cond } => {
                // Like CCMP: flags current in cpu.nzcv; the compare's or nzcv.
                let other = if cond >= 14 {
                    None
                } else {
                    self.cond(cond);
                    Some(self.a.jcc(Cc::Ae))
                };
                let n = self.vsrc(rn, 0);
                let m = self.vsrc(rm, 1);
                self.a.ucomis(dbl, n, m);
                self.emit_flags(Kind::Fp);
                if let Some(other) = other {
                    let done = self.a.jmp();
                    self.a.bind(other);
                    self.a.mov_ri(Rax, (nzcv as u64) << 28);
                    self.a.store(2, R15, OFF_NZCV, Rax);
                    self.a.bind(done);
                }
            }
            Insn::FpCsel { dbl, rd, rn, rm, cond } => {
                let n = self.vsrc(rn, 0);
                if cond >= 14 {
                    self.vst_scalar(rd, n, dbl);
                    return true;
                }
                let cc = match self.pending.and_then(|k| x86_cc(cond, k)) {
                    Some(cc) => cc,
                    None => {
                        self.cond(cond);
                        Cc::B
                    }
                };
                let both_clean = self.is_clean(rn, dbl) && self.is_clean(rm, dbl);
                self.a.movaps(0, n);
                let keep = self.a.jcc(cc);
                let m = self.vsrc(rm, 1);
                self.a.movaps(0, m);
                self.a.bind(keep);
                if both_clean {
                    self.vst_full(rd, 0);
                } else {
                    self.vst_scalar(rd, 0, dbl);
                }
            }
            Insn::FpToInt { sf, dbl, unsigned, round, rd, rn } => {
                let n = self.vsrc(rn, 0);
                let src = match round {
                    Round::Zero => n,
                    Round::Away => return false,
                    r => {
                        let mode = match r {
                            Round::Down => 1,
                            Round::Up => 2,
                            _ => 0,
                        };
                        self.a.round_s(dbl, 0, n, mode);
                        0
                    }
                };
                // Unsigned 32-bit goes through a 64-bit conversion.
                let wide = sf || unsigned;
                self.a.cvtts2si(dbl, wide, Rax, src);
                // Out of range (x86 returns the "integer indefinite") or NaN:
                // the interpreter saturates like A64.
                let slow = if unsigned && !sf {
                    self.a.mov_rr(true, Rcx, Rax);
                    self.a.shift_ri(Sh::Shr, true, Rcx, 32);
                    Cc::Ne
                } else if unsigned {
                    self.a.test_rr(true, Rax, Rax);
                    Cc::S
                } else if sf {
                    self.a.mov_ri(Rcx, 1 << 63);
                    self.a.alu_rr(Alu::Cmp, true, Rax, Rcx);
                    Cc::E
                } else {
                    self.a.alu_ri(Alu::Cmp, false, Rax, i32::MIN);
                    Cc::E
                };
                self.with_slow_path(slow, pc, word, |t| t.st(rd, Rax, sf));
            }
            Insn::IntToFp { sf, dbl, unsigned, rd, rn } => {
                let v = self.src(rn, Rax);
                if unsigned && sf {
                    // Above i64::MAX: the interpreter.
                    self.a.test_rr(true, v, v);
                    self.with_slow_path(Cc::S, pc, word, |t| {
                        t.a.sse_logic(0x57, 0, 0);
                        t.a.cvtsi2s(dbl, true, 0, v);
                        t.vst_scalar(rd, 0, dbl);
                    });
                    return true;
                }
                let (w, v) = if unsigned {
                    self.a.mov_rr(false, Rax, v); // zero-extend, convert as 64-bit
                    (true, Rax)
                } else {
                    (sf, v)
                };
                let t = self.vtarget(rd);
                self.a.sse_logic(0x57, t, t);
                self.a.cvtsi2s(dbl, w, t, v);
                self.vfinish(rd);
            }
            Insn::Simd(w) => match (neon(w), fixed_conv(w)) {
                (Some(n), _) => self.emit_neon(pc, w, n),
                (None, Some(fc)) => self.emit_fixed_conv(pc, w, fc),
                _ => return false,
            },
            Insn::DupElem { q, size: 0, rd, rn, index } => {
                self.a.mov_ri(Rax, index as u64 * 0x0101_0101);
                self.a.movd_to_xmm(false, 1, Rax);
                self.a.sse_imm(Some(0x66), &[0x70], 1, 1, 0); // pshufd: the index in every byte
                self.vreg_into(rn, 0);
                self.a.sse(Some(0x66), &[0x38, 0x00], 0, 1); // pshufb
                if !q {
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(rd, 0);
            }
            Insn::DupElem { q, size, rd, rn, index } if size >= 1 && (size < 3 || q) => {
                let x = self.vsrc(rn, 0);
                match size {
                    2 => self.a.sse_imm(Some(0x66), &[0x70], 0, x, index * 0x55),
                    3 => self.a.sse_imm(Some(0x66), &[0x70], 0, x, if index == 1 { 0xee } else { 0x44 }),
                    _ => {
                        // Halfword: bring its quadword low, spread it there, then
                        // copy the low quadword up.
                        let src = if index >= 4 {
                            self.a.sse_imm(Some(0x66), &[0x70], 0, x, 0xee);
                            0
                        } else {
                            x
                        };
                        self.a.sse_imm(Some(0xf2), &[0x70], 0, src, (index & 3) * 0x55); // pshuflw
                        self.a.punpcklqdq(0, 0);
                    }
                }
                if !q {
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(rd, 0);
            }
            Insn::DupGp { q, size, rd, rn } => {
                let g = self.src(rn, Rax);
                self.dup_into_xmm0(size, g);
                if !q {
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(rd, 0);
            }
            Insn::InsGp { size, rd, index, rn } => {
                self.vreg_into(rd, 0);
                let g = self.src(rn, Rax);
                match size {
                    0 => self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x20], 0, g as u8, index), // pinsrb
                    1 => self.a.sse_w_imm(Some(0x66), false, &[0xc4], 0, g as u8, index),       // pinsrw
                    _ => self.a.sse_w_imm(Some(0x66), size == 3, &[0x3a, 0x22], 0, g as u8, index), // pinsrd/q
                }
                self.vst_full(rd, 0);
            }
            Insn::InsElem { size: 2, rd, dst, rn, src } => {
                self.vreg_into(rd, 0);
                let x = self.vsrc(rn, 1);
                self.a.sse_imm(Some(0x66), &[0x3a, 0x21], 0, x, src << 6 | dst << 4); // insertps
                self.vst_full(rd, 0);
            }
            Insn::InsElem { size: 3, rd, dst, rn, src } => {
                if dst == 1 {
                    self.vreg_into(rd, 0);
                    let x = self.vsrc(rn, 1);
                    self.a.sse_imm(Some(0x66), &[0xc6], 0, x, src << 1); // shufpd: [rd0, rn[src]]
                } else {
                    self.vreg_into(rn, 0);
                    let d = self.vsrc(rd, 1);
                    self.a.sse_imm(Some(0x66), &[0xc6], 0, d, src | 2); // [rn[src], rd1]
                }
                self.vst_full(rd, 0);
            }
            _ => return false,
        }
        true
    }

    /// FCVTZS / FCVTZU / SCVTF / UCVTF with fractional bits: the integer
    /// conversion and a multiplication by a power of two (exact here, so the
    /// result is rounded once, as A64 does). Out-of-range and NaN inputs, and
    /// unsigned 64-bit sources above i64::MAX, go to the interpreter.
    fn emit_fixed_conv(&mut self, pc: u64, word: u32, fc: FixedConv) {
        let (sf, dbl, unsigned) = (fc.sf, fc.dbl, fc.unsigned);
        let scale = |up: bool| -> u64 {
            let e = if up { fc.fbits as i32 } else { -(fc.fbits as i32) };
            if dbl { 2f64.powi(e).to_bits() } else { 2f32.powi(e).to_bits() as u64 }
        };
        if fc.to_int {
            self.vreg_into(fc.rn, 0);
            self.a.mov_ri(Rax, scale(true));
            self.a.movd_to_xmm(dbl, 1, Rax);
            self.a.sse_scalar(0x59, dbl, 0, 1); // mul
            let wide = sf || unsigned;
            self.a.cvtts2si(dbl, wide, Rax, 0);
            let slow = if unsigned && !sf {
                self.a.mov_rr(true, Rcx, Rax);
                self.a.shift_ri(Sh::Shr, true, Rcx, 32);
                Cc::Ne
            } else if unsigned {
                self.a.test_rr(true, Rax, Rax);
                Cc::S
            } else if sf {
                self.a.mov_ri(Rcx, 1 << 63);
                self.a.alu_rr(Alu::Cmp, true, Rax, Rcx);
                Cc::E
            } else {
                self.a.alu_ri(Alu::Cmp, false, Rax, i32::MIN);
                Cc::E
            };
            let rd = Reg::zr(fc.rd as u32);
            self.with_slow_path(slow, pc, word, |t| t.st(rd, Rax, sf));
        } else {
            let v = self.src(Reg::zr(fc.rn as u32), Rax);
            let convert = |t: &mut Self, v: R, w: bool| {
                t.a.sse(None, &[0x57], 0, 0); // xorps
                t.a.cvtsi2s(dbl, w, 0, v);
                t.a.mov_ri(Rcx, scale(false));
                t.a.movd_to_xmm(dbl, 1, Rcx);
                t.a.sse_scalar(0x59, dbl, 0, 1);
                t.vst_scalar(fc.rd, 0, dbl);
            };
            if unsigned && sf {
                self.a.test_rr(true, v, v);
                self.with_slow_path(Cc::S, pc, word, |t| convert(t, v, true));
            } else if unsigned {
                self.a.mov_rr(false, Rax, v); // zero-extend, convert as 64-bit
                convert(self, Rax, true);
            } else {
                convert(self, v, sf);
            }
        }
    }

    /// Guest vector `v` copied into scratch xmm `x`.
    fn vreg_into(&mut self, v: u8, x: u8) {
        match self.vcache[v as usize] {
            Some(c) => self.a.movaps(x, c),
            None => self.a.movups_load(x, Self::vslot(v)),
        }
    }

    /// d (xmm) += / -= a (xmm) * guest vector `b` (cached or in memory).
    fn fma_with(&mut self, op: u8, dbl: bool, d: u8, a: u8, b: u8) {
        match self.vcache[b as usize] {
            Some(x) => self.a.vfma231(op, dbl, d, a, x),
            None => {
                let m = Self::vslot(b);
                self.a.vfma231_mem(op, dbl, d, a, m.base, m.disp);
            }
        }
    }

    /// Guest vector `v` widened into xmm `x`: its low (or `high`) half, lanes
    /// of size `size` (log2) sign- or zero-extended to twice the size.
    fn widen_into(&mut self, v: u8, x: u8, high: bool, signed: bool, size: u8) {
        const SX: [u8; 3] = [0x20, 0x23, 0x25]; // pmovsxbw / wd / dq
        const ZX: [u8; 3] = [0x30, 0x33, 0x35]; // pmovzx...
        let op = if signed { SX[size as usize] } else { ZX[size as usize] };
        let src = self.vsrc(v, x);
        if high {
            self.a.sse_imm(Some(0x66), &[0x70], x, src, 0xee); // pshufd: high half low
            self.a.sse(Some(0x66), &[0x38, op], x, x);
        } else {
            self.a.sse(Some(0x66), &[0x38, op], x, src);
        }
    }

    /// LD2 / ST2 / LD4 / ST4 at `m` (registers rd, rd + 1, ... modulo 32).
    /// Loads read all of memory before writing a register.
    fn emit_ldst_n(&mut self, n: Neon, regs: u8, load: bool, size: u8, m: Mem) {
        const LO: [u8; 4] = [0x60, 0x61, 0x62, 0x6c]; // punpckl bw / wd / dq / qdq
        const HI: [u8; 4] = [0x68, 0x69, 0x6a, 0x6d];
        let slot = |i: u8| Mem::at(R15, OFF_VTMP + 16 * i as i32);
        let reg = |i: u8| (n.rd + i) & 31;
        let at = |i: u8| Mem { disp: m.disp + 16 * i as i32, ..m };
        if regs == 2 {
            if load {
                if n.q {
                    self.a.movups_load(0, at(0));
                    self.a.movups_load(1, at(1));
                    if size < 2 {
                        // Even lanes low, odd lanes high in each block.
                        self.a.movups_store(slot(0), 1);
                        self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                        let even = Mem::at(Rax, 16 * if size == 0 { K_EVEN8 } else { K_EVEN16 } as i32);
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 0, even);
                        self.a.movups_load(1, slot(0));
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 1, even);
                    }
                    self.a.movups_store(slot(0), 0);
                    self.a.movups_store(slot(1), 1);
                    if size == 2 {
                        self.a.sse_mem_imm(None, &[0xc6], 0, slot(1), 0x88); // shufps: even lanes
                        self.a.movups_load(1, slot(0));
                        self.a.sse_mem_imm(None, &[0xc6], 1, slot(1), 0xdd); // odd lanes
                    } else {
                        self.a.sse_mem(Some(0x66), &[0x6c], 0, slot(1)); // punpcklqdq
                        self.a.movups_load(1, slot(0));
                        self.a.sse_mem(Some(0x66), &[0x6d], 1, slot(1)); // punpckhqdq
                    }
                    self.vst_full(reg(0), 0);
                    self.vst_full(reg(1), 1);
                } else {
                    // 16 bytes: the first register's lanes low, the second's high.
                    self.a.movups_load(0, at(0));
                    if size == 2 {
                        self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0xd8); // pshufd
                    } else {
                        self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                        let even = Mem::at(Rax, 16 * if size == 0 { K_EVEN8 } else { K_EVEN16 } as i32);
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 0, even);
                    }
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // pshufd: high half low
                    self.a.movq_xx(0, 0);
                    self.a.movq_xx(1, 1);
                    self.vst_full(reg(0), 0);
                    self.vst_full(reg(1), 1);
                }
            } else {
                self.vreg_into(reg(1), 1);
                self.a.movups_store(slot(0), 1);
                self.vreg_into(reg(0), 0);
                if n.q {
                    self.a.movaps(1, 0);
                    self.a.sse_mem(Some(0x66), &[LO[size as usize]], 0, slot(0));
                    self.a.sse_mem(Some(0x66), &[HI[size as usize]], 1, slot(0));
                    self.a.movups_store(at(0), 0);
                    self.a.movups_store(at(1), 1);
                } else {
                    self.a.sse_mem(Some(0x66), &[LO[size as usize]], 0, slot(0));
                    self.a.movups_store(at(0), 0);
                }
            }
            return;
        }
        // Four registers: 8- and 16-bit lanes are first grouped by register
        // within each 16-byte block (pshufb), then 32-bit lanes transposed.
        let group = |t: &mut Self, x: u8, store: bool| {
            if size < 2 {
                t.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let row = match (size, store) {
                    (0, _) => K_DEINT4_8,
                    (_, false) => K_DEINT4_16,
                    _ => K_INT4_16,
                };
                t.a.sse_mem(Some(0x66), &[0x38, 0x00], x, Mem::at(Rax, 16 * row as i32));
            }
        };
        if !n.q {
            // 32 bytes: blocks of lanes 0..1 (0..3, 0..7) and the rest.
            if load {
                for i in 0..2 {
                    self.a.movups_load(0, at(i));
                    group(self, 0, false);
                    self.a.movups_store(slot(i), 0);
                }
                for (i, op) in [(0u8, 0x62u8), (2, 0x6a)] {
                    self.a.movups_load(0, slot(0));
                    self.a.sse_mem(Some(0x66), &[op], 0, slot(1)); // punpckldq / punpckhdq
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // pshufd
                    self.a.movq_xx(0, 0);
                    self.a.movq_xx(1, 1);
                    self.vst_full(reg(i), 0);
                    self.vst_full(reg(i + 1), 1);
                }
            } else {
                for i in 0..4 {
                    self.vreg_into(reg(i), 0);
                    self.a.movups_store(slot(i), 0);
                }
                // x = (r0, r1) and y = (r2, r3) interleaved by dwords.
                for (a, b) in [(0u8, 1u8), (2, 3)] {
                    self.a.movups_load(0, slot(a));
                    self.a.sse_mem(Some(0x66), &[0x62], 0, slot(b));
                    self.a.movups_store(slot(a), 0);
                }
                for (i, op) in [(0u8, 0x6cu8), (1, 0x6d)] {
                    self.a.movups_load(0, slot(0));
                    self.a.sse_mem(Some(0x66), &[op], 0, slot(2));
                    group(self, 0, true);
                    self.a.movups_store(at(i), 0);
                }
            }
            return;
        }
        if load {
            for i in 0..4 {
                self.a.movups_load(0, at(i));
                group(self, 0, false);
                self.a.movups_store(slot(i), 0);
            }
        } else {
            for i in 0..4 {
                self.vreg_into(reg(i), 0);
                self.a.movups_store(slot(i), 0);
            }
        }
        if size <= 2 {
            // Rows (s0, s1) -> (lo, hi) by dwords, the same for (s2, s3).
            for (a, b) in [(0u8, 1u8), (2, 3)] {
                self.a.movups_load(0, slot(a));
                self.a.movaps(1, 0);
                self.a.sse_mem(Some(0x66), &[0x62], 0, slot(b)); // punpckldq
                self.a.sse_mem(Some(0x66), &[0x6a], 1, slot(b)); // punpckhdq
                self.a.movups_store(slot(a), 0);
                self.a.movups_store(slot(b), 1);
            }
        }
        // Results: (s0 lo s2), (s0 hi s2), (s1 lo s3), (s1 hi s3); stores of
        // 64-bit lanes pair (s0 lo s1), (s2 lo s3), (s0 hi s1), (s2 hi s3).
        let pairs: [(u8, u8, bool); 4] = if size <= 2 || load {
            [(0, 2, false), (0, 2, true), (1, 3, false), (1, 3, true)]
        } else {
            [(0, 1, false), (2, 3, false), (0, 1, true), (2, 3, true)]
        };
        for (i, &(a, b, hi)) in pairs.iter().enumerate() {
            self.a.movups_load(0, slot(a));
            self.a.sse_mem(Some(0x66), &[if hi { 0x6d } else { 0x6c }], 0, slot(b));
            if load {
                self.vst_full(reg(i as u8), 0);
            } else {
                group(self, 0, true);
                self.a.movups_store(at(i as u8), 0);
            }
        }
    }

    /// LD3 / ST3 of 32-bit lanes at `m` (blendps / pshufd).
    fn emit_ldst3(&mut self, n: Neon, load: bool, m: Mem) {
        let slot = |i: u8| Mem::at(R15, OFF_VTMP + 16 * i as i32);
        let reg = |i: u8| (n.rd + i) & 31;
        let at = |i: u8| Mem { disp: m.disp + 16 * i as i32, ..m };
        let blend = |t: &mut Self, x: u8, mem: Mem, mask: u8| t.a.sse_mem_imm(Some(0x66), &[0x3a, 0x0c], x, mem, mask);
        let pshufd_m = |t: &mut Self, x: u8, mem: Mem, imm: u8| t.a.sse_mem_imm(Some(0x66), &[0x70], x, mem, imm);
        if n.q {
            if load {
                // Blocks [a0 b0 c0 a1] [b1 c1 a2 b2] [c2 a3 b3 c3].
                for i in 0..3 {
                    self.a.movups_load(0, at(i));
                    self.a.movups_store(slot(i), 0);
                }
                for (j, m1, m2, p) in [(0u8, 0b0100u8, 0b0010u8, 0x6cu8), (1, 0b1001, 0b0100, 0xb1), (2, 0b0010, 0b1001, 0xc6)] {
                    self.a.movups_load(0, slot(0));
                    blend(self, 0, slot(1), m1);
                    blend(self, 0, slot(2), m2);
                    self.a.sse_imm(Some(0x66), &[0x70], 0, 0, p);
                    self.vst_full(reg(j), 0);
                }
            } else {
                for i in 0..3 {
                    self.vreg_into(reg(i), 0);
                    self.a.movups_store(slot(i), 0);
                }
                // (first source, its pshufd, then two (source, pshufd, lane mask)).
                for (b, (s0, p0), (s1, p1, k1), (s2, p2, k2)) in [
                    (0u8, (0u8, 0x40u8), (1u8, 0x00u8, 0b0010u8), (2u8, 0x00u8, 0b0100u8)),
                    (1, (1, 0x81), (2, 0x55, 0b0010), (0, 0xaa, 0b0100)),
                    (2, (2, 0xc2), (0, 0xff, 0b0010), (1, 0xff, 0b0100)),
                ] {
                    pshufd_m(self, 0, slot(s0), p0);
                    pshufd_m(self, 1, slot(s1), p1);
                    self.a.sse_imm(Some(0x66), &[0x3a, 0x0c], 0, 1, k1); // blendps
                    pshufd_m(self, 1, slot(s2), p2);
                    self.a.sse_imm(Some(0x66), &[0x3a, 0x0c], 0, 1, k2);
                    self.a.movups_store(at(b), 0);
                }
            }
            return;
        }
        let tail = Mem { disp: m.disp + 16, ..m };
        if load {
            // [a0 b0 c0 a1] and 8 bytes [b1 c1].
            self.a.movups_load(0, at(0));
            self.a.movups_store(slot(0), 0);
            self.a.load_xmm(true, 0, tail);
            self.a.movups_store(slot(1), 0);
            pshufd_m(self, 0, slot(0), 0x0c);
            self.a.movq_xx(0, 0);
            self.vst_full(reg(0), 0);
            for (j, p0, p1) in [(1u8, 0x01u8, 0x00u8), (2, 0x02, 0x01)] {
                pshufd_m(self, 0, slot(0), p0);
                pshufd_m(self, 1, slot(1), p1);
                self.a.sse(None, &[0x14], 0, 1); // unpcklps
                self.a.movq_xx(0, 0);
                self.vst_full(reg(j), 0);
            }
        } else {
            for i in 0..3 {
                self.vreg_into(reg(i), 0);
                self.a.movups_store(slot(i), 0);
            }
            self.a.movups_load(0, slot(0));
            self.a.sse_mem(None, &[0x14], 0, slot(1)); // unpcklps: a0 b0 a1 b1
            self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x84); // a0 b0 a0 a1
            pshufd_m(self, 1, slot(2), 0x00);
            self.a.sse_imm(Some(0x66), &[0x3a, 0x0c], 0, 1, 0b0100); // c0 in lane 2
            self.a.movups_store(at(0), 0);
            pshufd_m(self, 0, slot(1), 0x01);
            pshufd_m(self, 1, slot(2), 0x01);
            self.a.sse(None, &[0x14], 0, 1); // b1 c1
            self.a.store_xmm(true, tail, 0);
        }
    }

    /// Native code for an Advanced SIMD instruction `neon` accepted.
    /// xmm0 and xmm1 are scratch; results go through xmm0 unless loaded
    /// straight into their cache register.
    fn emit_neon(&mut self, pc: u64, word: u32, n: Neon) {
        let pfx = |dbl: bool| if dbl { Some(0x66) } else { None };
        let finish = |t: &mut Self, q: bool, rd: u8| {
            if !q {
                t.a.movq_xx(0, 0); // 64-bit forms clear the upper half
            }
            t.vst_full(rd, 0);
        };
        // Floating-point results in xmm0: a NaN in any lane that counts sends
        // the instruction to the interpreter (A64's NaN rules; rd is still
        // untouched), so the native path is exact in both NaN modes.
        let fp_finish = |t: &mut Self, dbl: bool, q: bool, rd: u8| {
            t.a.movaps(1, 0);
            t.a.sse_imm(if dbl { Some(0x66) } else { None }, &[0xc2], 1, 1, 3); // cmpunord
            t.a.sse(if dbl { Some(0x66) } else { None }, &[0x50], Rax as u8, 1); // movmsk
            if !q {
                t.a.alu_ri(Alu::And, false, Rax, 3);
            } else {
                t.a.test_rr(false, Rax, Rax);
            }
            t.with_slow_path(Cc::Ne, pc, word, |t| finish(t, q, rd));
        };
        // Add, sub, mul, div and sqrt follow x86's NaN rules unless A64-exact
        // NaNs are on (fp.rs; the interpreter does the same), when the x86
        // instruction takes the first A64 operand as its first operand: then
        // no check.
        let x86_nans = !crate::fp::exact_nan();
        match n.op {
            NeonOp::FpBin { op, dbl } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(pfx(dbl), &[op], 0, m);
                if x86_nans {
                    finish(self, n.q, n.rd);
                } else {
                    fp_finish(self, dbl, n.q, n.rd);
                }
            }
            NeonOp::FpFma { op, dbl } => {
                self.vreg_into(n.rd, 0);
                let a = self.vsrc(n.rn, 1);
                self.fma_with(op, dbl, 0, a, n.rm);
                fp_finish(self, dbl, n.q, n.rd);
            }
            NeonOp::FpBinElem { op, dbl, index } => {
                self.vreg_into(n.rm, 1);
                self.broadcast(dbl, 1, index);
                self.vreg_into(n.rn, 0);
                self.a.sse(pfx(dbl), &[op], 0, 1);
                if x86_nans {
                    finish(self, n.q, n.rd);
                } else {
                    fp_finish(self, dbl, n.q, n.rd);
                }
            }
            NeonOp::FpFmaElem { op, dbl, index } => {
                self.vreg_into(n.rm, 1);
                self.broadcast(dbl, 1, index);
                self.vreg_into(n.rd, 0);
                self.fma_with(op, dbl, 0, 1, n.rn);
                fp_finish(self, dbl, n.q, n.rd);
            }
            NeonOp::IntBin { ops } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(Some(0x66), ops, 0, m);
                finish(self, n.q, n.rd);
            }
            NeonOp::Ext { imm } => {
                if n.q {
                    // (m:n) >> imm bytes = palignr with m as the high part.
                    self.vreg_into(n.rm, 0);
                    let x = self.vsrc(n.rn, 1);
                    self.a.sse_imm(Some(0x66), &[0x3a, 0x0f], 0, x, imm);
                } else {
                    let x = self.vsrc(n.rn, 0);
                    self.a.movq_xx(0, x);
                    let m = self.vsrc(n.rm, 1);
                    self.a.punpcklqdq(0, m);
                    if imm != 0 {
                        self.a.sse_imm(Some(0x66), &[0x73], 3, 0, imm); // psrldq
                    }
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::Permute { op, size } => {
                const PUNPCKL: [u8; 4] = [0x60, 0x61, 0x62, 0x6c];
                const PUNPCKH: [u8; 4] = [0x68, 0x69, 0x6a, 0x6d];
                let sz = size as usize;
                // 64-bit forms of 32-bit elements: UZP1 / TRN1 = ZIP1, UZP2 / TRN2 = ZIP2.
                let op = if !n.q && size == 2 { if op & 4 == 0 { 3 } else { 7 } } else { op };
                self.vreg_into(n.rn, 0);
                match op {
                    3 | 7 if op == 3 || !n.q => {
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse(Some(0x66), &[PUNPCKL[sz]], 0, m);
                        if op == 7 {
                            self.a.sse_imm(Some(0x66), &[0x73], 3, 0, 8); // psrldq 8
                        }
                    }
                    7 => {
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse(Some(0x66), &[PUNPCKH[sz]], 0, m);
                    }
                    1 | 5 if size == 3 => {
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse(Some(0x66), &[if op == 1 { 0x6c } else { 0x6d }], 0, m);
                    }
                    1 | 5 => {
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse_imm(None, &[0xc6], 0, m, if op == 1 { 0x88 } else { 0xdd }); // shufps
                    }
                    2 | 6 if size == 3 => {
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse(Some(0x66), &[if op == 2 { 0x6c } else { 0x6d }], 0, m);
                    }
                    2 => {
                        // [n0, m0, n2, m2]: m moved up one lane, blended in.
                        self.vreg_into(n.rm, 1);
                        self.a.sse_imm(Some(0x66), &[0x73], 7, 1, 4); // pslldq 4
                        self.a.sse_imm(Some(0x66), &[0x3a, 0x0c], 0, 1, 0b1010); // blendps
                    }
                    _ => {
                        // TRN2: [n1, m1, n3, m3]: n moved down one lane.
                        self.a.sse_imm(Some(0x66), &[0x73], 3, 0, 4); // psrldq 4
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse_imm(Some(0x66), &[0x3a, 0x0c], 0, m, 0b1010);
                    }
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::FpStep { rsqrt, dbl } => {
                // xmm0 = constant; xmm0 -= n * m (fused); FRSQRTS halves it.
                self.vconst(0, dbl, if rsqrt { 3.0 } else { 2.0 });
                let a = self.vsrc(n.rn, 1);
                self.fma_with(0xbc, dbl, 0, a, n.rm);
                if rsqrt {
                    self.vconst(1, dbl, 0.5);
                    self.a.sse(pfx(dbl), &[0x59], 0, 1);
                }
                fp_finish(self, dbl, n.q, n.rd);
            }
            NeonOp::FpAbd { dbl } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(pfx(dbl), &[0x5c], 0, m);
                self.sign_mask(1, dbl, false);
                self.a.sse(None, &[0x54], 0, 1); // andps: clear the sign
                fp_finish(self, dbl, n.q, n.rd);
            }
            NeonOp::ScalarFabd { dbl } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(pfx(dbl), &[0x5c], 0, m);
                self.sign_mask(1, dbl, false);
                self.a.sse(None, &[0x54], 0, 1); // andps: clear the sign
                if dbl {
                    self.a.movq_xx(0, 0);
                } else {
                    self.a.sse_imm(Some(0x66), &[0x3a, 0x21], 0, 0, 0x0e); // insertps: lanes 1-3 zero
                }
                // A NaN result: interpreter (the other lanes are zero now).
                fp_finish(self, dbl, true, n.rd);
            }
            NeonOp::FpMinMax { max, dbl } => {
                // A NaN in an input lane: interpreter. Else maxps/minps both
                // ways, combined so that max(+0, -0) = +0 and min = -0.
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse_imm(pfx(dbl), &[0xc2], 0, m, 3); // cmpunord
                self.a.sse(pfx(dbl), &[0x50], Rax as u8, 0);
                if !n.q {
                    self.a.alu_ri(Alu::And, false, Rax, 3);
                } else {
                    self.a.test_rr(false, Rax, Rax);
                }
                let op = if max { 0x5f } else { 0x5d };
                self.with_slow_path(Cc::Ne, pc, word, |t| {
                    t.vreg_into(n.rn, 0);
                    let m = t.vsrc(n.rm, 1);
                    t.a.sse(pfx(dbl), &[op], 0, m);
                    t.vreg_into(n.rm, 1);
                    match t.vcache[n.rn as usize] {
                        Some(x) => t.a.sse(pfx(dbl), &[op], 1, x),
                        // VEX: the Cpu's vector slots are not 16-byte aligned.
                        None => {
                            let m = Self::vslot(n.rn);
                            t.a.vex_mem(dbl as u8, op, 1, 1, m.base, m.disp)
                        }
                    }
                    t.a.sse(None, &[if max { 0x54 } else { 0x56 }], 0, 1); // andps / orps
                    finish(t, n.q, n.rd);
                });
            }
            NeonOp::FpAddPair { dbl } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(Some(if dbl { 0x66 } else { 0xf2 }), &[0x7c], 0, m); // haddps / haddpd
                if !n.q {
                    self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x08); // lanes 0 and 2 down
                }
                fp_finish(self, dbl, n.q, n.rd);
            }
            NeonOp::FpCmp { pred, swap, dbl } => {
                let (a, b) = if swap { (n.rm, n.rn) } else { (n.rn, n.rm) };
                self.vreg_into(a, 0);
                let x = self.vsrc(b, 1);
                self.a.sse_imm(pfx(dbl), &[0xc2], 0, x, pred);
                finish(self, n.q, n.rd);
            }
            NeonOp::FpAbsNeg { neg, dbl } => {
                self.vreg_into(n.rn, 0);
                self.sign_mask(1, dbl, neg);
                self.a.sse(None, &[if neg { 0x57 } else { 0x54 }], 0, 1); // xorps / andps
                finish(self, n.q, n.rd);
            }
            NeonOp::Not => {
                self.vreg_into(n.rn, 0);
                self.a.sse(Some(0x66), &[0x76], 1, 1); // all ones
                self.a.sse(Some(0x66), &[0xef], 0, 1); // pxor
                finish(self, n.q, n.rd);
            }
            NeonOp::IntMla { mul, add, sub } => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(Some(0x66), mul, 0, m);
                if sub {
                    self.vreg_into(n.rd, 1);
                    self.a.sse(Some(0x66), &[add[0] - 4], 1, 0); // psubw / psubd
                    self.a.movaps(0, 1);
                } else {
                    let d = self.vsrc(n.rd, 1);
                    self.a.sse(Some(0x66), add, 0, d);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::ScalarDup { size, index } => {
                let x = self.vsrc(n.rn, 1);
                if size == 2 {
                    self.a.sse_imm(Some(0x66), &[0x3a, 0x21], 0, x, index << 6 | 0x0e); // insertps
                } else if index == 0 {
                    self.a.movq_xx(0, x);
                } else {
                    self.a.sse_imm(Some(0x66), &[0x70], 0, x, 0xee);
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(n.rd, 0);
            }
            NeonOp::ScalarMulElem { dbl, index } => {
                self.vreg_into(n.rm, 1);
                self.broadcast(dbl, 1, index);
                self.vreg_into(n.rn, 0);
                self.a.sse_scalar(0x59, dbl, 0, 1);
                if dbl {
                    self.a.movq_xx(0, 0);
                } else {
                    self.a.movss_zero_upper(0, 0);
                }
                // A NaN result: interpreter (A64's NaN rules).
                self.a.movaps(1, 0);
                self.a.sse_imm(pfx(dbl), &[0xc2], 1, 1, 3);
                self.a.sse(pfx(dbl), &[0x50], Rax as u8, 1);
                self.a.alu_ri(Alu::And, false, Rax, 1);
                self.with_slow_path(Cc::Ne, pc, word, |t| t.vst_full(n.rd, 0));
            }
            NeonOp::AddV { size } => {
                self.vreg_into(n.rn, 0);
                match size {
                    0 => {
                        // psadbw against zero: the byte sum of each quadword.
                        self.a.sse(Some(0x66), &[0xef], 1, 1);
                        self.a.sse(Some(0x66), &[0xf6], 0, 1);
                        if n.q {
                            self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0x4e);
                            self.a.sse(Some(0x66), &[0xd4], 0, 1); // paddq
                        }
                        self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x14], 0, Rax as u8, 0); // pextrb
                    }
                    1 => {
                        if n.q {
                            self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0x4e);
                            self.a.sse(Some(0x66), &[0xfd], 0, 1); // paddw
                        }
                        self.a.sse_imm(Some(0xf2), &[0x70], 1, 0, 0x4e); // pshuflw
                        self.a.sse(Some(0x66), &[0xfd], 0, 1);
                        self.a.sse_imm(Some(0xf2), &[0x70], 1, 0, 0xb1);
                        self.a.sse(Some(0x66), &[0xfd], 0, 1);
                        self.a.sse_w_imm(Some(0x66), false, &[0xc5], Rax as u8, 0, 0); // pextrw
                    }
                    _ => {
                        self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0x4e);
                        self.a.sse(Some(0x66), &[0xfe], 0, 1); // paddd
                        self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xb1);
                        self.a.sse(Some(0x66), &[0xfe], 0, 1);
                        self.a.movd_from_xmm(false, Rax, 0);
                    }
                }
                self.a.movd_to_xmm(false, 0, Rax); // zero above the scalar
                self.vst_full(n.rd, 0);
            }
            NeonOp::IntNegAbs { neg, size } => {
                if neg {
                    let x = self.vsrc(n.rn, 1);
                    self.a.sse(Some(0x66), &[0xef], 0, 0);
                    self.a.sse(Some(0x66), &[0xf8 + size], 0, x); // psubb..psubq
                } else {
                    let x = self.vsrc(n.rn, 1);
                    self.a.sse(Some(0x66), &[0x38, 0x1c + size], 0, x); // pabsb/w/d
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::Ushl { dbl } => {
                // A count of 64 (32) or more gives 0 in vpsllv / vpsrlv, so
                // left = n << (s & 0xff) and right = n >> (-s & 0xff) are each
                // zero unless the shift goes their way: the result is their OR.
                let keep_low_byte = |t: &mut Self, x: u8| {
                    let (op, bits) = if dbl { (0x73, 56) } else { (0x72, 24) };
                    t.a.sse_imm(Some(0x66), &[op], 6, x, bits); // psll
                    t.a.sse_imm(Some(0x66), &[op], 2, x, bits); // psrl
                };
                self.vreg_into(n.rm, 1);
                keep_low_byte(self, 1);
                self.vreg_into(n.rn, 0);
                self.a.vex_rr(2, 1, dbl, 0x47, 1, 0, 1); // vpsllv xmm1, xmm0, xmm1
                self.a.movups_store(Mem::at(R15, OFF_VTMP), 1);
                self.a.sse(Some(0x66), &[0xef], 1, 1);
                match self.vcache[n.rm as usize] {
                    Some(m) => self.a.vex_rr(1, 1, false, 0xfa, 1, 1, m), // vpsubd
                    None => self.a.vex_rm(1, 1, false, 0xfa, 1, 1, R15, OFF_V + 16 * n.rm as i32),
                }
                keep_low_byte(self, 1);
                self.a.vex_rr(2, 1, dbl, 0x45, 1, 0, 1); // vpsrlv xmm1, xmm0, xmm1
                self.a.vex_rm(1, 1, false, 0xeb, 0, 1, R15, OFF_VTMP); // vpor
                finish(self, n.q, n.rd);
            }
            NeonOp::ScvtfV => {
                let x = self.vsrc(n.rn, 0);
                self.a.sse(None, &[0x5b], 0, x); // cvtdq2ps
                finish(self, n.q, n.rd);
            }
            NeonOp::FcvtzsV => {
                // A64 saturates: x >= 2^31 gives 0x7fffffff and NaN gives 0,
                // where x86 gives 0x80000000 for both (below -2^31 both give
                // 0x80000000). Unity's jobs hit those lanes often, so no slow path.
                let x = self.vsrc(n.rn, 0);
                self.a.movups_store(Mem::at(R15, OFF_VTMP), x);
                self.a.mov_ri(Rax, 0x4f00_0000); // 2^31 as f32
                self.a.movd_to_xmm(false, 1, Rax);
                self.a.sse_imm(Some(0x66), &[0x70], 1, 1, 0); // pshufd: in every lane
                if x != 0 {
                    self.a.movaps(0, x);
                }
                self.a.sse_imm(None, &[0xc2], 1, 0, 2); // cmpleps: 2^31 <= x (false for NaN)
                self.a.sse(Some(0xf3), &[0x5b], 0, 0); // cvttps2dq
                self.a.sse(Some(0x66), &[0xef], 0, 1); // pxor: 0x80000000 -> 0x7fffffff
                self.a.movups_load(1, Mem::at(R15, OFF_VTMP));
                self.a.sse_imm(None, &[0xc2], 1, 1, 7); // cmpordps: not NaN
                self.a.sse(Some(0x66), &[0xdb], 0, 1); // pand: NaN lanes 0
                finish(self, n.q, n.rd);
            }
            NeonOp::FcvtzuV => {
                // Negative lanes and NaN give 0: maxps keeps its second operand
                // (0) when the first is NaN. Lanes from 2^31 on (0x80000000
                // after the conversion) take the interpreter; they are rare.
                let x = self.vsrc(n.rn, 0);
                if x != 0 {
                    self.a.movaps(0, x);
                }
                self.a.sse(Some(0x66), &[0xef], 1, 1); // pxor: 0
                self.a.sse(None, &[0x5f], 0, 1); // maxps xmm0, 0
                self.a.sse(Some(0xf3), &[0x5b], 0, 0); // cvttps2dq
                self.a.sse(Some(0x66), &[0x76], 1, 1); // all ones
                self.a.sse_imm(Some(0x66), &[0x72], 6, 1, 31); // pslld 31
                self.a.sse(Some(0x66), &[0x76], 1, 0); // pcmpeqd
                self.a.sse(None, &[0x50], Rax as u8, 1); // movmskps
                if !n.q {
                    self.a.alu_ri(Alu::And, false, Rax, 3);
                } else {
                    self.a.test_rr(false, Rax, Rax);
                }
                self.with_slow_path(Cc::Ne, pc, word, |t| finish(t, n.q, n.rd));
            }
            NeonOp::Xtn { size } => {
                self.vreg_into(n.rn, 0);
                match size {
                    0 => {
                        self.a.sse_imm(Some(0x66), &[0x71], 6, 0, 8); // psllw 8
                        self.a.sse_imm(Some(0x66), &[0x71], 2, 0, 8); // psrlw 8
                        self.a.sse(Some(0x66), &[0x67], 0, 0); // packuswb (exact: high bytes are 0)
                    }
                    1 => {
                        self.a.sse_imm(Some(0x66), &[0x72], 6, 0, 16); // pslld 16
                        self.a.sse_imm(Some(0x66), &[0x72], 2, 0, 16); // psrld 16
                        self.a.sse(Some(0x66), &[0x38, 0x2b], 0, 0); // packusdw
                    }
                    _ => self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x08), // pshufd: lanes 0, 2 low
                }
                if n.q {
                    // XTN2: into the high half, the low half stays.
                    self.vreg_into(n.rd, 1);
                    self.a.punpcklqdq(1, 0);
                    self.a.movaps(0, 1);
                } else {
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(n.rd, 0);
            }
            NeonOp::FpEstimate { rsqrt } => {
                let lanes = if n.q { 4u8 } else { 2 };
                self.vreg_into(n.rn, 0);
                // Every lane must give a normal result: FRSQRTE 0 < x < inf
                // (as signed ints: 0x007fffff < x < 0x7f800000); FRECPE
                // 0x007fffff < |x| < 0x7e800000 (exponent 1..=252).
                // Registers only: legacy SSE memory operands must be 16-byte
                // aligned, and Cpu's fields are not (a pcmpgtd on vtmp crashed
                // Azur Lane with a general protection fault).
                self.a.movaps(1, 0);
                if !rsqrt {
                    self.a.sse_imm(Some(0x66), &[0x72], 6, 1, 1); // pslld 1
                    self.a.sse_imm(Some(0x66), &[0x72], 2, 1, 1); // psrld 1: |x|
                }
                let hi = if rsqrt { 0x7f80_0000 } else { 0x7e80_0000 };
                self.a.mov_ri(Rax, 0x0080_0000);
                self.a.movd_to_xmm(false, 0, Rax);
                self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0); // pshufd: in every lane
                self.a.sse(Some(0x66), &[0x66], 0, 1); // pcmpgtd: 0x800000 > v (too small)
                self.a.sse(None, &[0x50], Rax as u8, 0); // movmskps
                self.a.mov_ri(Rcx, hi);
                self.a.movd_to_xmm(false, 0, Rcx);
                self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0);
                self.a.sse(Some(0x66), &[0x66], 0, 1); // pcmpgtd: hi > v (in range)
                self.a.sse(None, &[0x50], Rcx as u8, 0);
                self.a.alu_ri(Alu::Xor, false, Rax, 0xf);
                self.a.alu_rr(Alu::And, false, Rax, Rcx);
                let all = if n.q { 0xf } else { 0x3 };
                self.a.alu_ri(Alu::And, false, Rax, all);
                self.a.alu_ri(Alu::Cmp, false, Rax, all);
                let table = if rsqrt { RSQRTE_TABLE.as_ptr() as u64 } else { RECPE_TABLE.as_ptr() as u64 };
                self.with_slow_path(Cc::Ne, pc, word, |t| {
                    t.vreg_into(n.rn, 0); // x again (xmm0 held a constant)
                    for i in 0..lanes {
                        t.a.pextrd(Rax, 0, i);
                        t.a.mov_rr(false, Rcx, Rax);
                        t.a.shift_ri(Sh::Shr, false, Rcx, 15);
                        t.a.alu_ri(Alu::And, false, Rcx, if rsqrt { 0x1ff } else { 0xff });
                        t.a.shift_ri(Sh::Shl, false, Rcx, 2);
                        t.a.mov_ri(Rdx, table);
                        t.a.alu_rr(Alu::Add, true, Rdx, Rcx);
                        t.a.load(2, Rdx, Rdx, 0); // the fraction bits
                        if rsqrt {
                            // ((380 - exp) >> 1) << 23
                            t.a.shift_ri(Sh::Shr, false, Rax, 23);
                            t.a.mov_ri(Rcx, 380);
                            t.a.alu_rr(Alu::Sub, false, Rcx, Rax);
                            t.a.shift_ri(Sh::Shr, false, Rcx, 1);
                            t.a.shift_ri(Sh::Shl, false, Rcx, 23);
                        } else {
                            // sign | (253 - exp) << 23
                            t.a.mov_rr(false, Rcx, Rax);
                            t.a.alu_ri(Alu::And, false, Rcx, i32::MIN);
                            t.a.shift_ri(Sh::Shr, false, Rax, 23);
                            t.a.alu_ri(Alu::And, false, Rax, 0xff);
                            t.a.alu_ri(Alu::Xor, false, Rax, -1);
                            t.a.alu_ri(Alu::Add, false, Rax, 254);
                            t.a.shift_ri(Sh::Shl, false, Rax, 23);
                            t.a.alu_rr(Alu::Or, false, Rcx, Rax);
                        }
                        t.a.alu_rr(Alu::Or, false, Rcx, Rdx);
                        t.a.pinsrd(1, Rcx, i);
                    }
                    t.a.movaps(0, 1);
                    finish(t, n.q, n.rd);
                });
            }
            NeonOp::Shll { signed, es, sh } => {
                let x = self.vsrc(n.rn, 0);
                if n.q {
                    self.a.sse_imm(Some(0x66), &[0x70], 0, x, 0xee); // pshufd: high half down
                } else if x != 0 {
                    self.a.movaps(0, x);
                }
                // pmovzx/pmovsx bw, wd, dq (SSE4.1)
                let op = match (signed, es) {
                    (false, 8) => 0x30,
                    (false, 16) => 0x33,
                    (false, _) => 0x35,
                    (true, 8) => 0x20,
                    (true, 16) => 0x23,
                    (true, _) => 0x25,
                };
                self.a.sse(Some(0x66), &[0x38, op], 0, 0);
                if sh != 0 {
                    let shift = match es {
                        8 => 0x71,
                        16 => 0x72,
                        _ => 0x73,
                    };
                    self.a.sse_imm(Some(0x66), &[shift], 6, 0, sh); // psllw/d/q in the wide lanes
                }
                self.vst_full(n.rd, 0);
            }
            NeonOp::ShiftImm { kind, es, sh } => {
                self.vreg_into(n.rn, 0);
                // 66 0F 71/72/73 by lane size; /6 left, /2 logical right, /4 arithmetic right.
                let op = match es {
                    16 => 0x71,
                    32 => 0x72,
                    _ => 0x73,
                };
                let ext = match kind {
                    ShiftKind::Shl => 6,
                    ShiftKind::Ushr | ShiftKind::Usra => 2,
                    ShiftKind::Sshr | ShiftKind::Ssra => 4,
                };
                if es == 64 && ext == 4 {
                    // No 64-bit arithmetic shift: ((x >>> s) ^ k) - k, k = the
                    // shifted sign bit (a shift by 64 fills with signs, as by 63).
                    let s = sh.min(63);
                    self.a.sse_imm(Some(0x66), &[0x73], 2, 0, s); // psrlq
                    self.a.mov_ri(Rax, 1u64 << (63 - s));
                    self.a.movd_to_xmm(true, 1, Rax);
                    self.a.punpcklqdq(1, 1);
                    self.a.sse(Some(0x66), &[0xef], 0, 1); // pxor
                    self.a.sse(Some(0x66), &[0xfb], 0, 1); // psubq
                } else {
                    self.a.sse_imm(Some(0x66), &[op], ext, 0, sh); // a shift by the lane size gives 0 / all sign bits, as in A64
                }
                if matches!(kind, ShiftKind::Usra | ShiftKind::Ssra) {
                    let add = match es {
                        16 => 0xfd, // paddw
                        32 => 0xfe, // paddd
                        _ => 0xd4,  // paddq
                    };
                    let d = self.vsrc(n.rd, 1);
                    self.a.sse(Some(0x66), &[add], 0, d);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::MinMaxPair { op } => {
                if n.q {
                    // x' = [b0 b2 a0 a2], y' = [b1 b3 a1 a3]; op; swap the halves.
                    self.vreg_into(n.rn, 0);
                    self.vreg_into(n.rm, 1);
                    self.a.movups_store(Mem::at(R15, OFF_VTMP), 0);
                    self.a.vex_rm(1, 0, false, 0xc6, 0, 1, R15, OFF_VTMP); // vshufps xmm0, xmm1, [vtmp]
                    self.a.buf.push(0x88);
                    self.a.vex_rm(1, 0, false, 0xc6, 1, 1, R15, OFF_VTMP); // vshufps xmm1, xmm1, [vtmp]
                    self.a.buf.push(0xdd);
                    self.a.sse(Some(0x66), &[0x38, op], 0, 1);
                    self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x4e);
                } else {
                    // t = [a0 a1 b0 b1]; [a0 b0] op [a1 b1].
                    self.vreg_into(n.rn, 0);
                    let m = self.vsrc(n.rm, 1);
                    self.a.punpcklqdq(0, m);
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0x0d);
                    self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x08);
                    self.a.sse(Some(0x66), &[0x38, op], 0, 1);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::FpCmpZero { pred, zero_first, dbl } => {
                if zero_first {
                    let x = self.vsrc(n.rn, 1);
                    self.a.sse(None, &[0x57], 0, 0); // xorps
                    self.a.sse_imm(pfx(dbl), &[0xc2], 0, x, pred);
                } else {
                    self.vreg_into(n.rn, 0);
                    self.a.sse(None, &[0x57], 1, 1);
                    self.a.sse_imm(pfx(dbl), &[0xc2], 0, 1, pred);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::FpMinMaxPair { max, dbl } => {
                // a = the even lanes of n then m, b = the odd ones; then FMAX(a, b).
                let (sa, sb) = (Mem::at(R15, OFF_VTMP), Mem::at(R15, OFF_VTMP + 16));
                if dbl || n.q {
                    self.vreg_into(n.rm, 1);
                    self.a.movups_store(sb, 1);
                    self.vreg_into(n.rn, 0);
                    self.a.movaps(1, 0);
                    if dbl {
                        self.a.sse_mem(Some(0x66), &[0x6c], 0, sb); // punpcklqdq
                        self.a.sse_mem(Some(0x66), &[0x6d], 1, sb); // punpckhqdq
                    } else {
                        self.a.sse_mem_imm(None, &[0xc6], 0, sb, 0x88); // shufps: even lanes
                        self.a.sse_mem_imm(None, &[0xc6], 1, sb, 0xdd); // odd lanes
                    }
                } else {
                    self.vreg_into(n.rn, 0);
                    let m = self.vsrc(n.rm, 1);
                    self.a.sse(None, &[0x14], 0, m); // unpcklps: n0 m0 n1 m1
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // n1 m1 low
                }
                self.a.movups_store(sa, 0);
                self.a.movups_store(sb, 1);
                self.a.sse_imm(pfx(dbl), &[0xc2], 0, 1, 3); // cmpunord
                self.a.sse(pfx(dbl), &[0x50], Rax as u8, 0);
                if !n.q {
                    self.a.alu_ri(Alu::And, false, Rax, 3);
                } else {
                    self.a.test_rr(false, Rax, Rax);
                }
                let op = if max { 0x5f } else { 0x5d };
                self.with_slow_path(Cc::Ne, pc, word, |t| {
                    t.a.movups_load(0, sa);
                    t.a.sse_mem(pfx(dbl), &[op], 0, sb);
                    t.a.movups_load(1, sb);
                    t.a.sse_mem(pfx(dbl), &[op], 1, sa);
                    t.a.sse(None, &[if max { 0x54 } else { 0x56 }], 0, 1); // andps / orps: +0 / -0
                    finish(t, n.q, n.rd);
                });
            }
            NeonOp::Fcvtz64 { unsigned } => {
                let x = self.vsrc(n.rn, 0);
                self.a.cvtts2si(true, true, Rax, x);
                self.a.sse_imm(Some(0x66), &[0x70], 1, x, 0xee); // pshufd: d[1] low
                self.a.cvtts2si(true, true, Rcx, 1);
                let mut slow = Vec::new();
                if unsigned {
                    // Negative results (below -1, 2^63 or more, NaN): the interpreter.
                    self.a.mov_rr(true, Rdx, Rax);
                    self.a.alu_rr(Alu::Or, true, Rdx, Rcx);
                    slow.push(self.a.jcc(Cc::S));
                } else {
                    // The "integer indefinite" (out of range, NaN): the interpreter.
                    self.a.mov_ri(Rdx, 1 << 63);
                    self.a.alu_rr(Alu::Cmp, true, Rax, Rdx);
                    slow.push(self.a.jcc(Cc::E));
                    self.a.alu_rr(Alu::Cmp, true, Rcx, Rdx);
                    slow.push(self.a.jcc(Cc::E));
                }
                self.a.movd_to_xmm(true, 0, Rax);
                self.a.pinsrq_hi(0, Rcx);
                self.vst_full(n.rd, 0);
                let done = self.a.jmp();
                for f in slow {
                    self.a.bind(f);
                }
                self.call_helper(pc, word);
                self.a.bind(done);
            }
            NeonOp::ScalarFcvtz { unsigned, dbl } => {
                let x = self.vsrc(n.rn, 0);
                let wide = dbl || unsigned;
                self.a.cvtts2si(dbl, wide, Rax, x);
                let slow = if unsigned && !dbl {
                    self.a.mov_rr(true, Rcx, Rax);
                    self.a.shift_ri(Sh::Shr, true, Rcx, 32);
                    Cc::Ne
                } else if unsigned {
                    self.a.test_rr(true, Rax, Rax);
                    Cc::S
                } else if dbl {
                    self.a.mov_ri(Rcx, 1 << 63);
                    self.a.alu_rr(Alu::Cmp, true, Rax, Rcx);
                    Cc::E
                } else {
                    self.a.alu_ri(Alu::Cmp, false, Rax, i32::MIN);
                    Cc::E
                };
                self.with_slow_path(slow, pc, word, |t| {
                    t.a.movd_to_xmm(dbl, 0, Rax);
                    t.vst_full(n.rd, 0);
                });
            }
            NeonOp::Abd { signed, acc, size } => {
                const MAX: [[&[u8]; 3]; 2] = [[&[0x38, 0x3c], &[0xee], &[0x38, 0x3d]], [&[0xde], &[0x38, 0x3e], &[0x38, 0x3f]]];
                const MIN: [[&[u8]; 3]; 2] = [[&[0x38, 0x38], &[0xea], &[0x38, 0x39]], [&[0xda], &[0x38, 0x3a], &[0x38, 0x3b]]];
                let sz = size as usize;
                let (sm, sd) = (Mem::at(R15, OFF_VTMP), Mem::at(R15, OFF_VTMP + 16));
                // max(n, m) - min(n, m): |n - m| as an unsigned lane.
                self.vreg_into(n.rm, 1);
                self.a.movups_store(sm, 1);
                self.vreg_into(n.rn, 0);
                self.a.movaps(1, 0);
                self.a.sse_mem(Some(0x66), MAX[!signed as usize][sz], 0, sm);
                self.a.sse_mem(Some(0x66), MIN[!signed as usize][sz], 1, sm);
                self.a.sse(Some(0x66), &[[0xf8, 0xf9, 0xfa][sz]], 0, 1); // psub
                if acc {
                    self.a.movups_store(sd, 0);
                    self.vreg_into(n.rd, 0);
                    self.a.sse_mem(Some(0x66), &[[0xfc, 0xfd, 0xfe][sz]], 0, sd); // padd
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::MulB => {
                // Even bytes: the low byte of each 16-bit product; odd bytes:
                // the same of the high bytes, moved up.
                let lo = Mem::at(R15, OFF_VTMP);
                self.vreg_into(n.rn, 0);
                self.vreg_into(n.rm, 1);
                self.a.sse(Some(0x66), &[0xd5], 0, 1); // pmullw
                self.a.sse_imm(Some(0x66), &[0x71], 6, 0, 8); // psllw
                self.a.sse_imm(Some(0x66), &[0x71], 2, 0, 8); // psrlw
                self.a.movups_store(lo, 0);
                self.vreg_into(n.rn, 0);
                self.vreg_into(n.rm, 1);
                self.a.sse_imm(Some(0x66), &[0x71], 2, 0, 8);
                self.a.sse_imm(Some(0x66), &[0x71], 2, 1, 8);
                self.a.sse(Some(0x66), &[0xd5], 0, 1);
                self.a.sse_imm(Some(0x66), &[0x71], 6, 0, 8);
                self.a.sse_mem(Some(0x66), &[0xeb], 0, lo); // por
                finish(self, n.q, n.rd);
            }
            NeonOp::ShiftInsert { left, es, sh } => {
                let op = match es {
                    16 => 0x71,
                    32 => 0x72,
                    _ => 0x73,
                };
                let ones = if es == 64 { u64::MAX } else { (1u64 << es) - 1 };
                // The bits the shifted value covers, per lane.
                let lane = if left {
                    if sh as u32 >= es as u32 { 0 } else { (ones << sh) & ones }
                } else if sh as u32 >= es as u32 {
                    0
                } else {
                    ones >> sh
                };
                let pattern = match es {
                    16 => lane * 0x0001_0001_0001_0001,
                    32 => lane * 0x0000_0001_0000_0001,
                    _ => lane,
                };
                let shifted = Mem::at(R15, OFF_VTMP);
                self.vreg_into(n.rn, 0);
                self.a.sse_imm(Some(0x66), &[op], if left { 6 } else { 2 }, 0, sh);
                self.a.movups_store(shifted, 0);
                self.a.mov_ri(Rax, !pattern);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.punpcklqdq(1, 1);
                self.vreg_into(n.rd, 0);
                self.a.sse(Some(0x66), &[0xdb], 0, 1); // pand: rd's bits kept
                self.a.sse_mem(Some(0x66), &[0xeb], 0, shifted); // por
                finish(self, n.q, n.rd);
            }
            NeonOp::Shrn { es, sh, round } => {
                // Wide lanes of 2 * es bits: (+ rounding,) shift, keep the low half.
                self.vreg_into(n.rn, 0);
                let (shift_op, add) = match es {
                    8 => (0x71, 0xfd),
                    16 => (0x72, 0xfe),
                    _ => (0x73, 0xd4),
                };
                if round {
                    let lane = 1u64 << (sh - 1);
                    let pattern = match es {
                        8 => lane * 0x0001_0001_0001_0001,
                        16 => lane * 0x0000_0001_0000_0001,
                        _ => lane,
                    };
                    self.a.mov_ri(Rax, pattern);
                    self.a.movd_to_xmm(true, 1, Rax);
                    self.a.punpcklqdq(1, 1);
                    self.a.sse(Some(0x66), &[add], 0, 1);
                }
                self.a.sse_imm(Some(0x66), &[shift_op], 2, 0, sh); // psrl
                match es {
                    8 => {
                        self.a.sse_imm(Some(0x66), &[0x71], 6, 0, 8);
                        self.a.sse_imm(Some(0x66), &[0x71], 2, 0, 8);
                        self.a.sse(Some(0x66), &[0x67], 0, 0); // packuswb
                    }
                    16 => {
                        self.a.sse_imm(Some(0x66), &[0x72], 6, 0, 16);
                        self.a.sse_imm(Some(0x66), &[0x72], 2, 0, 16);
                        self.a.sse(Some(0x66), &[0x38, 0x2b], 0, 0); // packusdw
                    }
                    _ => self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x08), // pshufd
                }
                if n.q {
                    let tmp = Mem::at(R15, OFF_VTMP);
                    self.a.movups_store(tmp, 0);
                    self.vreg_into(n.rd, 0);
                    self.a.sse_mem(Some(0x66), &[0x6c], 0, tmp); // punpcklqdq
                    self.vst_full(n.rd, 0);
                } else {
                    finish(self, false, n.rd);
                }
            }
            NeonOp::Pmull => {
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse_imm(Some(0x66), &[0x3a, 0x44], 0, m, if n.q { 0x11 } else { 0x00 }); // pclmulqdq
                self.vst_full(n.rd, 0);
            }
            NeonOp::AddLp { signed, acc, size } => {
                let x = Mem::at(R15, OFF_VTMP);
                self.vreg_into(n.rn, 0);
                if !n.q {
                    self.a.movq_xx(0, 0);
                }
                match (size, signed) {
                    (0, _) => {
                        // pmaddubsw: unsigned bytes of the first operand times
                        // signed bytes of the second, adjacent sums.
                        self.a.mov_ri(Rax, 0x0101_0101_0101_0101);
                        self.a.movd_to_xmm(true, 1, Rax);
                        self.a.punpcklqdq(1, 1);
                        if signed {
                            self.a.movups_store(x, 0);
                            self.a.movaps(0, 1);
                            self.a.sse_mem(Some(0x66), &[0x38, 0x04], 0, x);
                        } else {
                            self.a.sse(Some(0x66), &[0x38, 0x04], 0, 1);
                        }
                    }
                    (1, true) => {
                        self.a.mov_ri(Rax, 0x0001_0001_0001_0001);
                        self.a.movd_to_xmm(true, 1, Rax);
                        self.a.punpcklqdq(1, 1);
                        self.a.sse(Some(0x66), &[0xf5], 0, 1); // pmaddwd
                    }
                    (1, false) | (2, false) => {
                        let (op, bits, add) = if size == 1 { (0x72u8, 16u8, 0xfeu8) } else { (0x73, 32, 0xd4) };
                        self.a.movaps(1, 0);
                        self.a.sse_imm(Some(0x66), &[op], 2, 1, bits); // the high halves
                        self.a.sse_imm(Some(0x66), &[op], 6, 0, bits); // the low halves
                        self.a.sse_imm(Some(0x66), &[op], 2, 0, bits);
                        self.a.sse(Some(0x66), &[add], 0, 1);
                    }
                    _ => {
                        // SADDLP of 32-bit lanes: even and odd lanes sign-extended.
                        self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0b11_01_11_01); // odd lanes low
                        self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0b10_00_10_00); // even lanes low
                        self.a.sse(Some(0x66), &[0x38, 0x25], 0, 0); // pmovsxdq
                        self.a.sse(Some(0x66), &[0x38, 0x25], 1, 1);
                        self.a.sse(Some(0x66), &[0xd4], 0, 1); // paddq
                    }
                }
                if acc {
                    let add = [0xfdu8, 0xfe, 0xd4][size as usize];
                    self.a.movups_store(x, 0);
                    self.vreg_into(n.rd, 0);
                    self.a.sse_mem(Some(0x66), &[add], 0, x);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::RbitB => {
                let lo = Mem::at(R15, OFF_VTMP);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let k = |row: usize| Mem::at(Rax, 16 * row as i32);
                self.vreg_into(n.rn, 1);
                self.a.sse_mem(Some(0x66), &[0xdb], 1, k(K_0F));
                self.a.movups_load(0, k(K_REV4HI));
                self.a.sse(Some(0x66), &[0x38, 0x00], 0, 1); // the low nibble reversed, high
                self.a.movups_store(lo, 0);
                self.vreg_into(n.rn, 1);
                self.a.sse_imm(Some(0x66), &[0x71], 2, 1, 4); // psrlw 4
                self.a.sse_mem(Some(0x66), &[0xdb], 1, k(K_0F));
                self.a.movups_load(0, k(K_REV4));
                self.a.sse(Some(0x66), &[0x38, 0x00], 0, 1);
                self.a.sse_mem(Some(0x66), &[0xeb], 0, lo);
                finish(self, n.q, n.rd);
            }
            NeonOp::FrintaV { dbl } => {
                // t = trunc(x); t + ((x's sign) | (|x - t| >= 0.5 ? 1 : 0)). A
                // NaN or infinity comes out as t (x quieted), as in A64.
                let (sx, st, sv) = (Mem::at(R15, OFF_VTMP), Mem::at(R15, OFF_VTMP + 16), Mem::at(R15, OFF_VTMP + 32));
                let base = if dbl { K_FP64 } else { K_FP32 };
                self.vreg_into(n.rn, 0);
                self.a.movups_store(sx, 0);
                self.a.sse_imm(Some(0x66), &[0x3a, if dbl { 0x09 } else { 0x08 }], 1, 0, 3 | 8); // trunc
                self.a.movups_store(st, 1);
                self.a.sse(pfx(dbl), &[0x5c], 0, 1); // d = x - t
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let k = |row: usize| Mem::at(Rax, 16 * row as i32);
                self.a.sse_mem(None, &[0x54], 0, k(base)); // |d|
                self.a.sse_mem_imm(pfx(dbl), &[0xc2], 0, k(base + 1), 5); // cmpnlt 0.5
                self.a.sse_mem(None, &[0x54], 0, k(base + 2)); // 1.0 or 0
                self.a.movups_store(sv, 0);
                self.a.movups_load(0, sx);
                self.a.sse_mem(None, &[0x54], 0, k(K_SIGN + if dbl { 3 } else { 2 })); // the sign
                self.a.sse_mem(None, &[0x56], 0, sv); // orps
                self.a.movups_load(1, st);
                self.a.sse(pfx(dbl), &[0x58], 1, 0); // t first: a NaN t stays
                self.a.movaps(0, 1);
                finish(self, n.q, n.rd);
            }
            NeonOp::ShiftBytes { kind, sh } => {
                self.vreg_into(n.rn, 0);
                let left = kind == ShiftKind::Shl;
                self.a.sse_imm(Some(0x66), &[0x71], if left { 6 } else { 2 }, 0, sh); // psllw / psrlw
                let lane: u64 = if left { (0xffu64 << sh) & 0xff } else { 0xff >> sh };
                self.a.mov_ri(Rax, lane * 0x0101_0101_0101_0101);
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.punpcklqdq(1, 1);
                self.a.sse(Some(0x66), &[0xdb], 0, 1); // pand
                if kind == ShiftKind::Usra {
                    let d = self.vsrc(n.rd, 1);
                    self.a.sse(Some(0x66), &[0xfc], 0, d); // paddb
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::UqAddSub32 { sub } => {
                // r = n +/- m; wrapped (r < n for add, m > n for sub, unsigned):
                // all ones / zero.
                let (sn, sr) = (Mem::at(R15, OFF_VTMP), Mem::at(R15, OFF_VTMP + 16));
                self.vreg_into(n.rn, 0);
                self.a.movups_store(sn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(Some(0x66), &[if sub { 0xfa } else { 0xfe }], 0, m); // psubd / paddd
                self.a.movups_store(sr, 0);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let sign = Mem::at(Rax, 16 * (K_SIGN + 2) as i32);
                if sub {
                    // borrow where m > n: mask = (m ^ s) > (n ^ s); r & !mask
                    self.vreg_into(n.rm, 0);
                    self.a.sse_mem(Some(0x66), &[0xef], 0, sign);
                    self.a.movups_load(1, sn);
                    self.a.sse_mem(Some(0x66), &[0xef], 1, sign);
                    self.a.sse(Some(0x66), &[0x66], 0, 1); // pcmpgtd
                    self.a.sse_mem(Some(0x66), &[0xdf], 0, sr); // pandn: !mask & r
                } else {
                    // carry where n > r: mask = (n ^ s) > (r ^ s); r | mask
                    self.a.movups_load(0, sn);
                    self.a.sse_mem(Some(0x66), &[0xef], 0, sign);
                    self.a.movups_load(1, sr);
                    self.a.sse_mem(Some(0x66), &[0xef], 1, sign);
                    self.a.sse(Some(0x66), &[0x66], 0, 1); // pcmpgtd
                    self.a.sse_mem(Some(0x66), &[0xeb], 0, sr); // por
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::ScalarCmp { kind } => {
                // 64-bit lanes: compare, the result in d[0], the upper half zero.
                self.vreg_into(n.rn, 0);
                self.vreg_into(n.rm, 1);
                match kind {
                    0 => self.a.sse(Some(0x66), &[0x38, 0x29], 0, 1), // pcmpeqq
                    1 => self.a.sse(Some(0x66), &[0x38, 0x37], 0, 1), // pcmpgtq
                    2 => {
                        // n >= m = !(m > n)
                        self.a.sse(Some(0x66), &[0x38, 0x37], 1, 0);
                        self.a.movaps(0, 1);
                        self.a.sse(Some(0x66), &[0x74], 1, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, 1);
                    }
                    3 | 4 => {
                        self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                        let sign = Mem::at(Rax, 16 * (K_SIGN + 3) as i32);
                        self.a.sse_mem(Some(0x66), &[0xef], 0, sign);
                        self.a.sse_mem(Some(0x66), &[0xef], 1, sign);
                        if kind == 3 {
                            self.a.sse(Some(0x66), &[0x38, 0x37], 0, 1);
                        } else {
                            self.a.sse(Some(0x66), &[0x38, 0x37], 1, 0);
                            self.a.movaps(0, 1);
                            self.a.sse(Some(0x66), &[0x74], 1, 1);
                            self.a.sse(Some(0x66), &[0xef], 0, 1);
                        }
                    }
                    _ => {
                        // CMTST: (n & m) != 0
                        self.a.sse(Some(0x66), &[0xdb], 0, 1);
                        self.a.sse(Some(0x66), &[0xef], 1, 1);
                        self.a.sse(Some(0x66), &[0x38, 0x29], 0, 1);
                        self.a.sse(Some(0x66), &[0x74], 1, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, 1);
                    }
                }
                self.a.movq_xx(0, 0);
                self.vst_full(n.rd, 0);
            }
            NeonOp::QXtn { kind, size } => {
                // Saturating narrow to lanes of 8 << size bits.
                self.vreg_into(n.rn, 0);
                match (kind, size) {
                    (0, 0) => self.a.sse(Some(0x66), &[0x63], 0, 0), // packsswb
                    (0, _) => self.a.sse(Some(0x66), &[0x6b], 0, 0), // packssdw
                    (2, 0) => self.a.sse(Some(0x66), &[0x67], 0, 0), // packuswb
                    (2, _) => self.a.sse(Some(0x66), &[0x38, 0x2b], 0, 0), // packusdw
                    (_, s) => {
                        // UQXTN: unsigned min first, then an exact pack.
                        let (bound, min_op, pack): (u64, &[u8], &[u8]) = if s == 0 {
                            (0x00ff_00ff_00ff_00ff, &[0x38, 0x3a], &[0x67]) // pminuw, packuswb
                        } else {
                            (0x0000_ffff_0000_ffff, &[0x38, 0x3b], &[0x38, 0x2b]) // pminud, packusdw
                        };
                        self.a.mov_ri(Rax, bound);
                        self.a.movd_to_xmm(true, 1, Rax);
                        self.a.punpcklqdq(1, 1);
                        self.a.sse(Some(0x66), min_op, 0, 1);
                        self.a.sse(Some(0x66), pack, 0, 0);
                    }
                }
                if n.q {
                    let tmp = Mem::at(R15, OFF_VTMP);
                    self.a.movups_store(tmp, 0);
                    self.vreg_into(n.rd, 0);
                    self.a.sse_mem(Some(0x66), &[0x6c], 0, tmp); // punpcklqdq
                    self.vst_full(n.rd, 0);
                } else {
                    finish(self, false, n.rd);
                }
            }
            NeonOp::MulElem { acc, size, index } => {
                // The element in every lane of xmm1.
                self.vreg_into(n.rm, 1);
                if size == 2 {
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 1, index * 0x55); // pshufd
                } else {
                    let b = 2 * index as u64;
                    self.a.mov_ri(Rax, (b | (b + 1) << 8) * 0x0001_0001);
                    self.a.movd_to_xmm(false, 0, Rax);
                    self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0); // pshufd
                    self.a.sse(Some(0x66), &[0x38, 0x00], 1, 0); // pshufb
                }
                self.vreg_into(n.rn, 0);
                if size == 2 {
                    self.a.sse(Some(0x66), &[0x38, 0x40], 0, 1); // pmulld
                } else {
                    self.a.sse(Some(0x66), &[0xd5], 0, 1); // pmullw
                }
                if acc != 0 {
                    let tmp = Mem::at(R15, OFF_VTMP);
                    self.a.movups_store(tmp, 0);
                    self.vreg_into(n.rd, 0);
                    let op = match (acc, size) {
                        (1, 1) => 0xfd,
                        (1, _) => 0xfe,
                        (_, 1) => 0xf9,
                        _ => 0xfa,
                    };
                    self.a.sse_mem(Some(0x66), &[op], 0, tmp);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::ScalarFmaElem { sub, dbl, index } => {
                // rd = rd +/- rn * rm[index] (scalar), fused; upper bits zero.
                self.vreg_into(n.rm, 1);
                self.broadcast(dbl, 1, index);
                self.vreg_into(n.rd, 0);
                match self.vcache[n.rn as usize] {
                    Some(x) => self.a.vfma231(if sub { 0xbd } else { 0xb9 }, dbl, 0, x, 1),
                    None => {
                        let tmp = Mem::at(R15, OFF_VTMP);
                        self.a.movups_store(tmp, 1);
                        self.vreg_into(n.rn, 1);
                        self.a.vfma231_mem(if sub { 0xbd } else { 0xb9 }, dbl, 0, 1, R15, OFF_VTMP);
                        let _ = tmp;
                    }
                }
                if dbl {
                    self.a.movq_xx(0, 0);
                } else {
                    self.a.movss_zero_upper(0, 0);
                }
                // A NaN result: interpreter (A64's NaN rules for fused ops).
                self.a.ucomis(dbl, 0, 0);
                self.with_slow_path(Cc::P, pc, word, |t| t.vst_full(n.rd, 0));
            }
            NeonOp::Widen { op, signed, size } => {
                const ADD: [u8; 4] = [0xfc, 0xfd, 0xfe, 0xd4];
                const SUB: [u8; 4] = [0xf8, 0xf9, 0xfa, 0xfb];
                let d = size as usize + 1; // result lane size (log2)
                let tmp = Mem::at(R15, OFF_VTMP);
                match op {
                    0b0100 | 0b0110 => {
                        // ADDHN / SUBHN (U: rounding): the high half of each sum.
                        let d = size as usize + 1;
                        self.vreg_into(n.rn, 0);
                        let m = self.vsrc(n.rm, 1);
                        self.a.sse(Some(0x66), &[if op == 0b0100 { ADD[d] } else { SUB[d] }], 0, m);
                        let half = 8u8 << size; // 8, 16, 32 bits
                        if !signed {
                            let lane = 1u64 << (half - 1);
                            let pattern = match d {
                                1 => lane * 0x0001_0001_0001_0001,
                                2 => lane * 0x0000_0001_0000_0001,
                                _ => lane,
                            };
                            self.a.mov_ri(Rax, pattern);
                            self.a.movd_to_xmm(true, 1, Rax);
                            self.a.punpcklqdq(1, 1);
                            self.a.sse(Some(0x66), &[ADD[d]], 0, 1);
                        }
                        match d {
                            1 => {
                                self.a.sse_imm(Some(0x66), &[0x71], 2, 0, 8); // psrlw
                                self.a.sse(Some(0x66), &[0x67], 0, 0); // packuswb
                            }
                            2 => {
                                self.a.sse_imm(Some(0x66), &[0x72], 2, 0, 16); // psrld
                                self.a.sse(Some(0x66), &[0x38, 0x2b], 0, 0); // packusdw
                            }
                            _ => {
                                self.a.sse_imm(Some(0x66), &[0x73], 2, 0, 32); // psrlq
                                self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0x08); // pshufd: dwords 0, 2
                            }
                        }
                        if n.q {
                            self.a.movups_store(tmp, 0);
                            self.vreg_into(n.rd, 0);
                            self.a.sse_mem(Some(0x66), &[0x6c], 0, tmp); // punpcklqdq
                            self.vst_full(n.rd, 0);
                        } else {
                            finish(self, false, n.rd);
                        }
                        return;
                    }
                    0b0001 | 0b0011 => {
                        // ADDW / SUBW: wide n, widened m.
                        self.widen_into(n.rm, 1, n.q, signed, size);
                        self.vreg_into(n.rn, 0);
                        self.a.sse(Some(0x66), &[if op == 0b0001 { ADD[d] } else { SUB[d] }], 0, 1);
                    }
                    _ => {
                        self.widen_into(n.rn, 0, n.q, signed, size);
                        self.widen_into(n.rm, 1, n.q, signed, size);
                        match op {
                            0b0000 => self.a.sse(Some(0x66), &[ADD[d]], 0, 1),
                            0b0010 => self.a.sse(Some(0x66), &[SUB[d]], 0, 1),
                            0b0101 | 0b0111 => {
                                // |n - m| (exact in the wider lanes)
                                self.a.sse(Some(0x66), &[SUB[d]], 0, 1);
                                self.a.sse(Some(0x66), &[0x38, if d == 1 { 0x1d } else { 0x1e }], 0, 0); // pabsw / pabsd
                            }
                            _ => match d {
                                1 => self.a.sse(Some(0x66), &[0xd5], 0, 1),       // pmullw
                                2 => self.a.sse(Some(0x66), &[0x38, 0x40], 0, 1), // pmulld
                                _ if signed => self.a.sse(Some(0x66), &[0x38, 0x28], 0, 1), // pmuldq
                                _ => self.a.sse(Some(0x66), &[0xf4], 0, 1),       // pmuludq
                            },
                        }
                        if matches!(op, 0b1000 | 0b1010 | 0b0101) {
                            // MLAL / MLSL / ABAL: rd +/- the result.
                            self.a.movups_store(tmp, 0);
                            self.vreg_into(n.rd, 0);
                            self.a.sse_mem(Some(0x66), &[if op == 0b1010 { SUB[d] } else { ADD[d] }], 0, tmp);
                        }
                    }
                }
                self.vst_full(n.rd, 0);
            }
            NeonOp::Cnt => {
                let lo = Mem::at(R15, OFF_VTMP);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let k = |row: usize| Mem::at(Rax, 16 * row as i32);
                for high in [false, true] {
                    self.vreg_into(n.rn, 1);
                    if high {
                        self.a.sse_imm(Some(0x66), &[0x71], 2, 1, 4); // psrlw 4
                    }
                    self.a.sse_mem(Some(0x66), &[0xdb], 1, k(K_0F)); // pand
                    self.a.movups_load(0, k(K_POPCNT));
                    self.a.sse(Some(0x66), &[0x38, 0x00], 0, 1); // pshufb
                    if high {
                        self.a.sse_mem(Some(0x66), &[0xfc], 0, lo); // paddb
                    } else {
                        self.a.movups_store(lo, 0);
                    }
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::AddLv { signed } => {
                self.vreg_into(n.rn, 0);
                if signed {
                    // x + 128 per byte, unsigned; the sum corrected below.
                    self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                    self.a.sse_mem(Some(0x66), &[0xef], 0, Mem::at(Rax, 16 * K_SIGN as i32));
                }
                if !n.q {
                    self.a.movq_xx(0, 0);
                }
                self.a.sse(Some(0x66), &[0xef], 1, 1);
                self.a.sse(Some(0x66), &[0xf6], 0, 1); // psadbw: a sum per 8 bytes
                if n.q {
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // pshufd
                    self.a.sse(Some(0x66), &[0xd4], 0, 1); // paddq
                }
                self.a.movd_from_xmm(false, Rax, 0);
                if signed {
                    // 8 lanes stay counted when !q: the zeroed upper bytes add 0.
                    self.a.alu_ri(Alu::Sub, false, Rax, if n.q { 16 * 128 } else { 8 * 128 });
                }
                self.a.movzx(1, Rax, Rax);
                self.a.movd_to_xmm(false, 0, Rax);
                self.vst_full(n.rd, 0);
            }
            NeonOp::MinMaxV { ops, size } => {
                self.vreg_into(n.rn, 0);
                let mut width = if n.q { 16u8 } else { 8 };
                while width > 1 << size {
                    width /= 2;
                    self.a.movaps(1, 0);
                    self.a.sse_imm(Some(0x66), &[0x73], 3, 1, width); // psrldq
                    self.a.sse(Some(0x66), ops, 0, 1);
                }
                self.a.movd_from_xmm(false, Rax, 0);
                if size < 2 {
                    self.a.movzx(size, Rax, Rax);
                }
                self.a.movd_to_xmm(false, 0, Rax);
                self.vst_full(n.rd, 0);
            }
            NeonOp::Shuffle { row } => {
                self.vreg_into(n.rn, 0);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                self.a.sse_mem(Some(0x66), &[0x38, 0x00], 0, Mem::at(Rax, 16 * row as i32)); // pshufb
                finish(self, n.q, n.rd);
            }
            NeonOp::Rev32H => {
                let x = self.vsrc(n.rn, 0);
                self.a.sse_imm(Some(0xf2), &[0x70], 0, x, 0xb1); // pshuflw
                self.a.sse_imm(Some(0xf3), &[0x70], 0, 0, 0xb1); // pshufhw
                finish(self, n.q, n.rd);
            }
            NeonOp::PermuteSmall { op, size } => {
                let uzp2 = op == 5;
                if op & 3 == 1 {
                    // UZP1 / UZP2: even (odd) lanes of n, then of m.
                    let row = if size == 0 { K_EVEN8 } else { K_EVEN16 };
                    self.vreg_into(n.rn, 0);
                    self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                    let even = Mem::at(Rax, 16 * row as i32);
                    if n.q {
                        self.vreg_into(n.rm, 1);
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 0, even);
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 1, even);
                        self.a.sse(Some(0x66), &[if uzp2 { 0x6d } else { 0x6c }], 0, 1);
                    } else {
                        let m = self.vsrc(n.rm, 1);
                        self.a.punpcklqdq(0, m);
                        self.a.sse_mem(Some(0x66), &[0x38, 0x00], 0, even);
                        if uzp2 {
                            self.a.sse_imm(Some(0x66), &[0x73], 3, 0, 8); // psrldq 8
                        }
                    }
                } else {
                    // TRN1: n's even lanes, m's even lanes above them; TRN2: odd.
                    let (op_imm, bits) = if size == 0 { (0x71u8, 8u8) } else { (0x72, 16) };
                    self.vreg_into(n.rn, 0);
                    self.vreg_into(n.rm, 1);
                    if op == 2 {
                        self.a.sse_imm(Some(0x66), &[op_imm], 6, 0, bits); // n low lanes
                        self.a.sse_imm(Some(0x66), &[op_imm], 2, 0, bits);
                        self.a.sse_imm(Some(0x66), &[op_imm], 6, 1, bits); // m into the high lanes
                    } else {
                        self.a.sse_imm(Some(0x66), &[op_imm], 2, 0, bits); // n's high lanes low
                        self.a.sse_imm(Some(0x66), &[op_imm], 2, 1, bits); // m's high lanes kept
                        self.a.sse_imm(Some(0x66), &[op_imm], 6, 1, bits);
                    }
                    self.a.sse(Some(0x66), &[0xeb], 0, 1); // por
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::ScalarScvtf { dbl, unsigned } => {
                let x = self.vsrc(n.rn, 1);
                self.a.movd_from_xmm(dbl, Rax, x);
                let convert = move |t: &mut Self| {
                    t.a.sse(None, &[0x57], 0, 0);
                    // Unsigned 32-bit: zero-extended, converted as 64-bit.
                    t.a.cvtsi2s(dbl, dbl || unsigned, 0, Rax);
                    t.vst_full(n.rd, 0);
                };
                if unsigned && dbl {
                    // Above i64::MAX: the interpreter.
                    self.a.test_rr(true, Rax, Rax);
                    self.with_slow_path(Cc::S, pc, word, convert);
                } else {
                    convert(self);
                }
            }
            NeonOp::Tbl { len } => {
                // Per table register k: pshufb with index - 16k, moved so that
                // 0..=15 keep bit 7 clear and everything else sets it (zero).
                let idx = Mem::at(R15, OFF_VTMP);
                let mask = Mem::at(R15, OFF_VTMP + 16);
                self.vreg_into(n.rm, 0);
                self.a.movups_store(idx, 0);
                self.a.sse(Some(0x66), &[0xef], 0, 0); // pxor: the result
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                for k in 0..len {
                    self.a.movups_load(1, idx);
                    if k > 0 {
                        self.a.sse_mem(Some(0x66), &[0xf8], 1, Mem::at(Rax, 16 * (K_16 + k as usize - 1) as i32)); // psubb
                    }
                    self.a.sse_mem(Some(0x66), &[0xdc], 1, Mem::at(Rax, 16 * K_70 as i32)); // paddusb
                    self.a.movups_store(mask, 1);
                    self.vreg_into((n.rn + k) % 32, 1);
                    self.a.sse_mem(Some(0x66), &[0x38, 0x00], 1, mask); // pshufb
                    self.a.sse(Some(0x66), &[0xeb], 0, 1); // por
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::UcvtfV => {
                self.vreg_into(n.rn, 0);
                self.a.movaps(1, 0);
                self.a.sse_imm(Some(0x66), &[0x72], 2, 0, 16); // psrld: high halves
                self.a.sse_imm(Some(0x66), &[0x72], 6, 1, 16); // pslld
                self.a.sse_imm(Some(0x66), &[0x72], 2, 1, 16); // psrld: low halves
                self.a.sse(None, &[0x5b], 0, 0); // cvtdq2ps, exact below 2^16
                self.a.sse(None, &[0x5b], 1, 1);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                self.a.sse_mem(None, &[0x59], 0, Mem::at(Rax, 16 * K_F65536 as i32)); // mulps, exact
                self.a.sse(None, &[0x58], 0, 1); // addps: the one rounding
                finish(self, n.q, n.rd);
            }
            NeonOp::Cvtf64 { unsigned } => {
                let x = self.vsrc(n.rn, 0);
                self.a.movd_from_xmm(true, Rax, x);
                self.a.pextrq_hi(Rcx, x);
                let convert = move |t: &mut Self| {
                    t.a.sse_logic(0x57, 0, 0);
                    t.a.cvtsi2s(true, true, 0, Rax);
                    t.a.sse_logic(0x57, 1, 1);
                    t.a.cvtsi2s(true, true, 1, Rcx);
                    t.a.sse(Some(0x66), &[0x14], 0, 1); // unpcklpd
                    t.vst_full(n.rd, 0);
                };
                if unsigned {
                    self.a.mov_rr(true, Rdx, Rax);
                    self.a.alu_rr(Alu::Or, true, Rdx, Rcx);
                    self.with_slow_path(Cc::S, pc, word, convert);
                } else {
                    convert(self);
                }
            }
            NeonOp::ScalarFaddp { dbl } => {
                self.vreg_into(n.rn, 0);
                if dbl {
                    self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // pshufd: d[1] low
                    self.a.sse_scalar(0x58, true, 0, 1);
                    self.a.movq_xx(0, 0);
                } else {
                    self.a.sse(Some(0xf3), &[0x16], 1, 0); // movshdup: s[1] low
                    self.a.sse_scalar(0x58, false, 0, 1);
                    self.a.movss_zero_upper(0, 0);
                }
                if x86_nans {
                    finish(self, false, n.rd);
                } else {
                    fp_finish(self, dbl, false, n.rd);
                }
            }
            NeonOp::ScalarAddp => {
                self.vreg_into(n.rn, 0);
                self.a.sse_imm(Some(0x66), &[0x70], 1, 0, 0xee); // pshufd
                self.a.sse(Some(0x66), &[0xd4], 0, 1); // paddq
                self.a.movq_xx(0, 0);
                self.vst_full(n.rd, 0);
            }
            NeonOp::AddPair { size } => {
                if size == 3 {
                    let tmp = Mem::at(R15, OFF_VTMP);
                    self.vreg_into(n.rm, 1);
                    self.a.movups_store(tmp, 1);
                    self.vreg_into(n.rn, 0);
                    self.a.movaps(1, 0);
                    self.a.sse_mem(Some(0x66), &[0x6c], 0, tmp); // punpcklqdq: n0, m0
                    self.a.sse_mem(Some(0x66), &[0x6d], 1, tmp); // punpckhqdq: n1, m1
                    self.a.sse(Some(0x66), &[0xd4], 0, 1); // paddq
                } else {
                    let op = if size == 1 { 0x01 } else { 0x02 }; // phaddw / phaddd
                    self.vreg_into(n.rn, 0);
                    let m = self.vsrc(n.rm, 1);
                    if n.q {
                        self.a.sse(Some(0x66), &[0x38, op], 0, m);
                    } else {
                        self.a.punpcklqdq(0, m);
                        self.a.sse(Some(0x66), &[0x38, op], 0, 0);
                    }
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::Sshl => {
                // left = n << (s & 0xff) is 0 for negative s (as a byte it is
                // 128 or more); right = n >> (-s & 0xff) (arithmetic) counts
                // only where s < 0.
                let left = Mem::at(R15, OFF_VTMP);
                let neg = Mem::at(R15, OFF_VTMP + 16);
                let low_byte = |t: &mut Self, x: u8| {
                    t.a.sse_imm(Some(0x66), &[0x72], 6, x, 24); // pslld
                    t.a.sse_imm(Some(0x66), &[0x72], 2, x, 24); // psrld
                };
                self.vreg_into(n.rm, 1);
                low_byte(self, 1);
                self.vreg_into(n.rn, 0);
                self.a.vex_rr(2, 1, false, 0x47, 1, 0, 1); // vpsllvd xmm1, xmm0, xmm1
                self.a.movups_store(left, 1);
                self.vreg_into(n.rm, 1);
                self.a.sse_imm(Some(0x66), &[0x72], 6, 1, 24); // pslld
                self.a.sse_imm(Some(0x66), &[0x72], 4, 1, 31); // psrad: s < 0
                self.a.movups_store(neg, 1);
                self.a.sse(Some(0x66), &[0xef], 1, 1);
                match self.vcache[n.rm as usize] {
                    Some(m) => self.a.vex_rr(1, 1, false, 0xfa, 1, 1, m), // vpsubd
                    None => self.a.vex_rm(1, 1, false, 0xfa, 1, 1, R15, OFF_V + 16 * n.rm as i32),
                }
                low_byte(self, 1);
                self.a.vex_rr(2, 1, false, 0x46, 1, 0, 1); // vpsravd xmm1, xmm0, xmm1
                self.a.sse_mem(Some(0x66), &[0xdb], 1, neg); // pand
                self.a.sse_mem(Some(0x66), &[0xeb], 1, left); // por
                self.a.movaps(0, 1);
                finish(self, n.q, n.rd);
            }
            NeonOp::CmpZero { kind, size } => {
                const EQ: [&[u8]; 4] = [&[0x74], &[0x75], &[0x76], &[0x38, 0x29]];
                const GT: [&[u8]; 4] = [&[0x64], &[0x65], &[0x66], &[0x38, 0x37]];
                let sz = size as usize;
                match kind {
                    0 | 1 | 4 => {
                        self.vreg_into(n.rn, 0);
                        self.a.sse(Some(0x66), &[0xef], 1, 1);
                        self.a.sse(Some(0x66), if kind == 0 { EQ[sz] } else { GT[sz] }, 0, 1);
                    }
                    _ => {
                        self.vreg_into(n.rn, 1);
                        self.a.sse(Some(0x66), &[0xef], 0, 0);
                        self.a.sse(Some(0x66), GT[sz], 0, 1); // 0 > n
                    }
                }
                if kind >= 3 {
                    // CMGE = !(n < 0), CMLE = !(n > 0)
                    self.a.sse(Some(0x66), &[0x74], 1, 1);
                    self.a.sse(Some(0x66), &[0xef], 0, 1);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::CmpUnsigned { hs, size } => {
                const GT: [&[u8]; 4] = [&[0x64], &[0x65], &[0x66], &[0x38, 0x37]];
                // Signed compare with both sign bits flipped.
                self.vreg_into(n.rn, 0);
                self.vreg_into(n.rm, 1);
                self.a.mov_ri(Rax, K.0.as_ptr() as u64);
                let sign = Mem::at(Rax, 16 * (K_SIGN + size as usize) as i32);
                self.a.sse_mem(Some(0x66), &[0xef], 0, sign);
                self.a.sse_mem(Some(0x66), &[0xef], 1, sign);
                if hs {
                    // n >= m = !(m > n)
                    self.a.sse(Some(0x66), GT[size as usize], 1, 0);
                    self.a.movaps(0, 1);
                    self.a.sse(Some(0x66), &[0x74], 1, 1);
                    self.a.sse(Some(0x66), &[0xef], 0, 1);
                } else {
                    self.a.sse(Some(0x66), GT[size as usize], 0, 1);
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::CmGe { size } => {
                const GT: [&[u8]; 4] = [&[0x64], &[0x65], &[0x66], &[0x38, 0x37]];
                self.vreg_into(n.rm, 0);
                let x = self.vsrc(n.rn, 1);
                self.a.sse(Some(0x66), GT[size as usize], 0, x); // m > n
                self.a.sse(Some(0x66), &[0x74], 1, 1);
                self.a.sse(Some(0x66), &[0xef], 0, 1);
                finish(self, n.q, n.rd);
            }
            NeonOp::CmTst { size } => {
                const EQ: [&[u8]; 4] = [&[0x74], &[0x75], &[0x76], &[0x38, 0x29]];
                self.vreg_into(n.rn, 0);
                let m = self.vsrc(n.rm, 1);
                self.a.sse(Some(0x66), &[0xdb], 0, m); // pand
                self.a.sse(Some(0x66), &[0xef], 1, 1);
                self.a.sse(Some(0x66), EQ[size as usize], 0, 1); // == 0
                self.a.sse(Some(0x66), &[0x74], 1, 1);
                self.a.sse(Some(0x66), &[0xef], 0, 1); // != 0
                finish(self, n.q, n.rd);
            }
            NeonOp::OrrBicImm { bic, imm } => {
                self.a.mov_ri(Rax, if bic { !imm } else { imm });
                self.a.movd_to_xmm(true, 1, Rax);
                self.a.punpcklqdq(1, 1);
                self.vreg_into(n.rd, 0);
                self.a.sse(Some(0x66), &[if bic { 0xdb } else { 0xeb }], 0, 1); // pand / por
                finish(self, n.q, n.rd);
            }
            NeonOp::FpUnary { round, dbl } => {
                let x = self.vsrc(n.rn, 0);
                match round {
                    None => self.a.sse(pfx(dbl), &[0x51], 0, x), // sqrtps / sqrtpd
                    Some(mode) => self.a.sse_imm(Some(0x66), &[0x3a, if dbl { 0x09 } else { 0x08 }], 0, x, mode | 8),
                }
                // FRINT returns a NaN quieted on both architectures.
                if round.is_some() || x86_nans {
                    finish(self, n.q, n.rd);
                } else {
                    fp_finish(self, dbl, n.q, n.rd);
                }
            }
            NeonOp::Fcvtl { half } => {
                let x = self.vsrc(n.rn, 0);
                let src = if n.q {
                    self.a.sse_imm(Some(0x66), &[0x70], 0, x, 0xee); // pshufd: the high half low
                    0
                } else {
                    x
                };
                if half {
                    self.a.vex_rr(2, 1, false, 0x13, 0, 0, src); // vcvtph2ps
                } else {
                    self.a.sse(None, &[0x5a], 0, src); // cvtps2pd
                }
                // NaNs: the interpreter (A64's NaN rules).
                fp_finish(self, !half, true, n.rd);
            }
            NeonOp::Fcvtn { half } => {
                let x = self.vsrc(n.rn, 0);
                // A NaN source: the interpreter.
                self.a.movaps(1, x);
                self.a.sse_imm(pfx(!half), &[0xc2], 1, 1, 3); // cmpunord
                self.a.sse(pfx(!half), &[0x50], Rax as u8, 1); // movmsk
                self.a.test_rr(false, Rax, Rax);
                self.with_slow_path(Cc::Ne, pc, word, move |t| {
                    if half {
                        t.a.vex_rr_imm(3, 1, false, 0x1d, x, 0, 0, 4); // vcvtps2ph xmm0, x (current mode)
                    } else {
                        t.a.sse(Some(0x66), &[0x5a], 0, x); // cvtpd2ps
                    }
                    if n.q {
                        // FCVTN2: into the upper half, the lower half kept.
                        t.vreg_into(n.rd, 1);
                        t.a.punpcklqdq(1, 0);
                        t.vst_full(n.rd, 1);
                    } else {
                        t.vst_full(n.rd, 0);
                    }
                });
            }
            NeonOp::Rev64 { size } => {
                let x = self.vsrc(n.rn, 0);
                if size == 2 {
                    self.a.sse_imm(Some(0x66), &[0x70], 0, x, 0xb1); // pshufd
                } else {
                    self.a.sse_imm(Some(0xf2), &[0x70], 0, x, 0x1b); // pshuflw
                    self.a.sse_imm(Some(0xf3), &[0x70], 0, 0, 0x1b); // pshufhw
                }
                finish(self, n.q, n.rd);
            }
            NeonOp::LdStN { regs, load, size, post } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let total = if n.q { 16 } else { 8 } * regs as i64;
                let (m, _) = self.address(base, Addr::Offset(0));
                self.emit_ldst_n(n, regs, load, size, m);
                if post {
                    self.post_multi(base, m, n.rm, total);
                }
            }
            NeonOp::LdSt3Small { load, post, size } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let (m, _) = self.address(base, Addr::Offset(0));
                let variant = size as usize * 2 + n.q as usize;
                let slot = |i: u8| Mem::at(R15, OFF_VTMP + 16 * i as i32);
                let at = |i: u8| Mem { disp: m.disp + 16 * i as i32, ..m };
                let blocks = if n.q { 3 } else { 2 };
                if load {
                    for b in 0..blocks {
                        if n.q || b == 0 {
                            self.a.movups_load(0, at(b));
                        } else {
                            self.a.load_xmm(true, 0, at(b)); // the last 8 bytes
                        }
                        self.a.movups_store(slot(b), 0);
                    }
                    self.a.mov_ri(Rax, LD3_MASKS.0.as_ptr() as u64);
                    for j in 0..3u8 {
                        self.a.sse(Some(0x66), &[0xef], 0, 0);
                        for b in 0..blocks {
                            self.a.movups_load(1, slot(b));
                            let mask = 16 * (variant * 9 + j as usize * 3 + b as usize);
                            self.a.sse_mem(Some(0x66), &[0x38, 0x00], 1, Mem::at(Rax, mask as i32));
                            self.a.sse(Some(0x66), &[0xeb], 0, 1);
                        }
                        self.vst_full((n.rd + j) & 31, 0);
                    }
                } else {
                    for j in 0..3u8 {
                        self.vreg_into((n.rd + j) & 31, 0);
                        self.a.movups_store(slot(j), 0);
                    }
                    self.a.mov_ri(Rax, ST3_MASKS.0.as_ptr() as u64);
                    for b in 0..blocks {
                        self.a.sse(Some(0x66), &[0xef], 0, 0);
                        for j in 0..3u8 {
                            self.a.movups_load(1, slot(j));
                            let mask = 16 * (variant * 9 + b as usize * 3 + j as usize);
                            self.a.sse_mem(Some(0x66), &[0x38, 0x00], 1, Mem::at(Rax, mask as i32));
                            self.a.sse(Some(0x66), &[0xeb], 0, 1);
                        }
                        if n.q || b == 0 {
                            self.a.movups_store(at(b), 0);
                        } else {
                            self.a.store_xmm(true, at(b), 0);
                        }
                    }
                }
                if post {
                    self.post_multi(base, m, n.rm, if n.q { 48 } else { 24 });
                }
            }
            NeonOp::LdSt3 { load, post } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let (m, _) = self.address(base, Addr::Offset(0));
                self.emit_ldst3(n, load, m);
                if post {
                    self.post_multi(base, m, n.rm, if n.q { 48 } else { 24 });
                }
            }
            NeonOp::Ld1 { count, load, post } if post && n.rm != 31 => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let bytes = if n.q { 16 } else { 8 };
                let (m, _) = self.address(base, Addr::Offset(0));
                for i in 0..count {
                    let v = (n.rd + i) & 31;
                    let at = Mem { disp: m.disp + (bytes * i as i64) as i32, ..m };
                    if load {
                        if n.q { self.a.movups_load(0, at) } else { self.a.load_xmm(true, 0, at) }
                        self.vst_full(v, 0);
                    } else {
                        let x = self.vsrc(v, 0);
                        if n.q { self.a.movups_store(at, x) } else { self.a.store_xmm(true, at, x) }
                    }
                }
                self.post_multi(base, m, n.rm, 0);
            }
            NeonOp::Ld1 { count, load, post } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let bytes = if n.q { 16 } else { 8 };
                let total = bytes * count as i64;
                let (m, post_by) = self.address(base, if post { Addr::Post(total) } else { Addr::Offset(0) });
                for i in 0..count {
                    let v = (n.rd + i) & 31;
                    let at = Mem { disp: m.disp + (bytes * i as i64) as i32, ..m };
                    if load {
                        let t = self.vcache[v as usize].unwrap_or(0);
                        if n.q { self.a.movups_load(t, at) } else { self.a.load_xmm(true, t, at) }
                        if self.vcache[v as usize].is_none() {
                            self.a.movups_store(Self::vslot(v), 0);
                        }
                    } else {
                        let x = self.vsrc(v, 0);
                        if n.q { self.a.movups_store(at, x) } else { self.a.store_xmm(true, at, x) }
                    }
                }
                self.post_index(base, m, post_by);
            }
            NeonOp::LdSt1Lane { load, esize, index, post } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let (m, post_by) = self.address(base, if post { Addr::Post(1 << esize) } else { Addr::Offset(0) });
                if load {
                    self.a.load_m(esize, Rax, m);
                    self.vreg_into(n.rd, 0);
                    match esize {
                        0 => self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x20], 0, Rax as u8, index), // pinsrb
                        1 => self.a.sse_w_imm(Some(0x66), false, &[0xc4], 0, Rax as u8, index),       // pinsrw
                        _ => self.a.sse_w_imm(Some(0x66), esize == 3, &[0x3a, 0x22], 0, Rax as u8, index), // pinsrd/q
                    }
                    self.vst_full(n.rd, 0);
                } else {
                    let x = self.vsrc(n.rd, 0);
                    match esize {
                        0 => self.a.sse_w_imm(Some(0x66), false, &[0x3a, 0x14], x, Rax as u8, index), // pextrb
                        1 => self.a.sse_w_imm(Some(0x66), false, &[0xc5], Rax as u8, x, index),       // pextrw
                        _ => self.a.sse_w_imm(Some(0x66), esize == 3, &[0x3a, 0x16], x, Rax as u8, index), // pextrd/q
                    }
                    self.a.store_m(esize, m, Rax);
                }
                self.post_index(base, m, post_by);
            }
            NeonOp::Ld1R { esize, post } => {
                let base = if n.rn == 31 { Reg::Sp } else { Reg::X(n.rn) };
                let (m, post_by) = self.address(base, if post { Addr::Post(1 << esize) } else { Addr::Offset(0) });
                self.a.load_m(esize, Rax, m);
                self.dup_into_xmm0(esize, Rax);
                if !n.q {
                    self.a.movq_xx(0, 0);
                }
                self.vst_full(n.rd, 0);
                self.post_index(base, m, post_by);
            }
        }
    }

    /// xmm0 = the low `8 << esize` bits of `g` in every lane (SSE only).
    fn dup_into_xmm0(&mut self, esize: u8, g: R) {
        self.a.movd_to_xmm(esize == 3, 0, g);
        match esize {
            0 => {
                self.a.sse(Some(0x66), &[0x60], 0, 0); // punpcklbw: byte twice
                self.a.sse(Some(0x66), &[0x61], 0, 0); // punpcklwd: four times
                self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0); // pshufd: everywhere
            }
            1 => {
                self.a.sse_imm(Some(0xf2), &[0x70], 0, 0, 0); // pshuflw: low four words
                self.a.punpcklqdq(0, 0);
            }
            2 => self.a.sse_imm(Some(0x66), &[0x70], 0, 0, 0), // pshufd
            _ => self.a.punpcklqdq(0, 0),
        }
    }

    /// xmm `x` = `v` in every lane (single or double).
    fn vconst(&mut self, x: u8, dbl: bool, v: f64) {
        let bits = if dbl { v.to_bits() } else { (v as f32).to_bits() as u64 };
        self.a.mov_ri(Rax, bits);
        self.a.movd_to_xmm(dbl, x, Rax);
        if dbl {
            self.a.punpcklqdq(x, x);
        } else {
            self.a.sse_imm(Some(0x66), &[0x70], x, x, 0); // pshufd: lane 0 everywhere
        }
    }

    /// xmm `x` = per lane the sign bit only (`sign`) or everything but it.
    fn sign_mask(&mut self, x: u8, dbl: bool, sign: bool) {
        self.a.sse(Some(0x66), &[0x76], x, x); // pcmpeqd: all ones
        let (op, ext) = match (dbl, sign) {
            (false, false) => (0x72, 2), // psrld 1
            (false, true) => (0x72, 6),  // pslld 31
            (true, false) => (0x73, 2),  // psrlq 1
            (true, true) => (0x73, 6),   // psllq 63
        };
        let amount = if !sign { 1 } else if dbl { 63 } else { 31 };
        self.a.sse_imm(Some(0x66), &[op], ext, x, amount);
    }

    /// Lane `index` of xmm `x` copied into all its lanes (shufps / shufpd).
    fn broadcast(&mut self, dbl: bool, x: u8, index: u8) {
        if dbl {
            self.a.sse_imm(Some(0x66), &[0xc6], x, x, if index == 1 { 3 } else { 0 });
        } else {
            self.a.sse_imm(None, &[0xc6], x, x, index * 0x55);
        }
    }

    /// Load or store of 1 << size bytes between guest vector `v` and `m`.
    /// `scratch_idx` picks xmm0 or xmm1 for an uncached register.
    fn fp_access(&mut self, size: u8, load: bool, v: u8, m: Mem, scratch_idx: u8) {
        if load {
            let t = self.vcache[v as usize].unwrap_or(scratch_idx);
            match size {
                0 | 1 => {
                    self.a.load_m(size, Rax, m);
                    self.a.movd_to_xmm(false, t, Rax);
                }
                2 => self.a.load_xmm(false, t, m),
                3 => self.a.load_xmm(true, t, m),
                _ => self.a.movups_load(t, m),
            }
            if self.vcache[v as usize].is_none() {
                self.a.movups_store(Self::vslot(v), t);
            }
        } else {
            let x = self.vsrc(v, scratch_idx);
            match size {
                0 | 1 => {
                    self.a.movd_from_xmm(false, Rax, x);
                    self.a.store_m(size, m, Rax);
                }
                2 => self.a.store_xmm(false, m, x),
                3 => self.a.store_xmm(true, m, x),
                _ => self.a.movups_store(m, x),
            }
        }
    }

    /// x86 CF = `cond` holds on cpu.nzcv (uses rdx, rcx).
    fn cond(&mut self, cond: u8) {
        self.a.load(2, Rdx, R15, OFF_NZCV);
        self.a.shift_ri(Sh::Shr, false, Rdx, 28);
        self.a.mov_ri(Rcx, cond_mask(cond) as u64);
        self.a.bt_rr(Rcx, Rdx);
    }

    fn extend(&mut self, h: R, ext: Extend) {
        match ext {
            Extend::Uxtb => self.a.movzx(0, h, h),
            Extend::Uxth => self.a.movzx(1, h, h),
            Extend::Uxtw => self.a.mov_rr(false, h, h),
            Extend::Sxtb => self.a.movsx(0, true, h, h),
            Extend::Sxth => self.a.movsx(1, true, h, h),
            Extend::Sxtw => self.a.movsx(2, true, h, h),
            Extend::Uxtx | Extend::Sxtx => {}
        }
    }

    /// h &= ones(width) (width < size of the operation). Uses rdx.
    fn mask(&mut self, h: R, sf: bool, width: u32) {
        let size = if sf { 64 } else { 32 };
        if width >= size {
            return;
        }
        match width {
            8 => self.a.movzx(0, h, h),
            16 => self.a.movzx(1, h, h),
            32 => self.a.mov_rr(false, h, h),
            _ => {
                self.a.mov_ri(Rdx, (1u64 << width) - 1);
                self.a.alu_rr(Alu::And, sf, h, Rdx);
            }
        }
    }

    fn call_helper(&mut self, pc: u64, word: u32) {
        self.helper += 1;
        if std::env::var_os("NYAN_TRACE_HELPER").is_some() {
            eprintln!("nyan: slow path for {word:#010x} at {pc:#x}: {:?}", decode(word));
        }
        self.materialize();
        self.write_back();
        self.store_globals();
        self.a.mov_ri(Rax, pc);
        self.a.store(3, R15, OFF_PC, Rax);
        self.a.mov_rr(true, Rdi, R15);
        self.a.mov_ri(Rsi, word as u64);
        self.a.mov_ri(Rax, helper_exec as *const () as usize as u64);
        self.a.call_r(Rax);
        self.a.test_rr(true, Rax, Rax);
        let f = self.a.jcc(Cc::Ne);
        // The Cpu is current (the interpreter may have written registers).
        self.exits_mem.push(f);
        // The interpreter may have changed any register.
        self.load_globals();
        self.load_cached();
    }

    /// The memory operand of a load/store, and the base update to make after
    /// the access (post-index). Pre-index updates the base right away. Uses
    /// rcx (uncached base) and rdx (index, large offset). No flags touched.
    fn address(&mut self, rn: Reg, addr: Addr) -> (Mem, Option<i64>) {
        let base = self.src(rn, Rcx);
        match addr {
            Addr::Offset(o) => match i32::try_from(o) {
                Ok(d) => (Mem::at(base, d), None),
                Err(_) => {
                    self.a.mov_ri(Rdx, o as u64);
                    (Mem { base, index: Some((Rdx, 0)), disp: 0 }, None)
                }
            },
            Addr::Pre(o) => {
                self.a.lea_m(true, base, Mem::at(base, o as i32));
                if base == Rcx {
                    self.st(rn, Rcx, true);
                }
                (Mem::at(base, 0), None)
            }
            Addr::Post(o) => (Mem::at(base, 0), Some(o)),
            Addr::Reg { rm, ext, shift } => {
                let index = match ext {
                    Extend::Uxtx | Extend::Sxtx => self.src(rm, Rdx),
                    _ => {
                        let r = self.src(rm, Rdx);
                        if r != Rdx {
                            self.a.mov_rr(true, Rdx, r);
                        }
                        self.extend(Rdx, ext);
                        Rdx
                    }
                };
                if shift > 3 {
                    // 128-bit elements: x86 scales by at most 8, so double first.
                    if index != Rdx {
                        self.a.mov_rr(true, Rdx, index);
                    }
                    self.a.lea_m(true, Rdx, Mem { base: Rdx, index: Some((Rdx, 0)), disp: 0 });
                    return (Mem { base, index: Some((Rdx, shift - 1)), disp: 0 }, None);
                }
                (Mem { base, index: Some((index, shift)), disp: 0 }, None)
            }
        }
    }

    /// Post-index: base += offset after the access.
    /// Post-index of a multiple-structure load / store: by register `rm`
    /// (not 31), else by `size` bytes; `m` from `address(rn, Offset(0))`.
    fn post_multi(&mut self, rn: Reg, m: Mem, rm: u8, size: i64) {
        if rm == 31 {
            self.post_index(rn, m, Some(size));
            return;
        }
        let r = self.src(Reg::X(rm), Rdx);
        self.a.lea_m(true, m.base, Mem { base: m.base, index: Some((r, 0)), disp: 0 });
        if m.base == Rcx {
            self.st(rn, Rcx, true);
        }
    }

    fn post_index(&mut self, rn: Reg, m: Mem, post: Option<i64>) {
        if let Some(o) = post {
            self.a.lea_m(true, m.base, Mem::at(m.base, o as i32));
            if m.base == Rcx {
                self.st(rn, Rcx, true);
            }
        }
    }

    /// Loads into guest `rt` (its cache register directly when it has one).
    fn load_into(&mut self, rt: Reg, size: u8, op: MemOp, m: Mem) {
        let d = self.host(rt).unwrap_or(Rax);
        match op {
            MemOp::LoadSx64 => self.a.load_sx_m(size, true, d, m),
            MemOp::LoadSx32 => self.a.load_sx_m(size, false, d, m),
            _ => self.a.load_m(size, d, m),
        }
        if d == Rax {
            self.st(rt, Rax, true);
        }
    }

    /// Does the translation of `insn` leave the x86 flags alone?
    fn keeps_flags(insn: &Insn) -> bool {
        match *insn {
            Insn::Adr { .. }
            | Insn::LoadLiteral { .. }
            | Insn::Nop
            | Insn::Prefetch
            | Insn::AcqRel { .. }
            | Insn::Mem { .. }
            | Insn::Pair { .. } => true,
            Insn::MovWide { op, .. } => op != MovOp::K,
            Insn::FpMem { .. }
            | Insn::FpPair { .. }
            | Insn::FpLiteral { .. }
            | Insn::FpImm { .. }
            | Insn::Movi { .. }
            | Insn::FmovToGp { .. }
            | Insn::FmovFromGp { .. }
            | Insn::Fp1 { op: Fp1Op::Mov, .. } => true,
            Insn::VecLogic { .. } => true,
            Insn::AddSubImm { flags, .. } => !flags,
            Insn::AddSubShift { flags, sub, shift, amount, .. } => {
                !flags && !sub && shift == Shift::Lsl && amount <= 3
            }
            Insn::AddSubExt { flags, sub, lsl, .. } => !flags && !sub && lsl <= 3,
            // MOV / MVN (register)
            Insn::LogicShift { op: LogicOp::Orr, rn: Reg::Zr, amount: 0, .. } => true,
            _ => false,
        }
    }

    /// Translates one instruction; true if it ends the block.
    fn insn(&mut self, pc: u64, word: u32, insn: Insn, _next: Option<Insn>) -> bool {
        // A compare kept for replay needs its sources: before this instruction
        // writes one, its flags go back into x86 form (and are saved in
        // cpu.flag_save below if this instruction destroys them).
        if let Some((.., srcs)) = self.flag_src {
            let mut writes = 0u32;
            each_reg(&insn, &mut |r, w| {
                if let (true, Some(i)) = (w, reg_index(r)) {
                    writes |= 1 << i;
                }
            });
            if writes & srcs != 0 {
                if self.replay.is_some() {
                    self.restore_flags();
                }
                self.flag_src = None;
            }
        }
        // Flags still in x86 form: keep them for direct users, drop them when
        // overwritten unread, otherwise make cpu.nzcv current first.
        if let Some(kind) = self.pending.or(self.saved) {
            let direct = match insn {
                Insn::BCond { cond, .. } => cond >= 14 || x86_cc(cond, kind).is_some(),
                Insn::FpCsel { cond, .. } => cond >= 14 || x86_cc(cond, kind).is_some(),
                // CSNEG computes its neg before the select: never direct.
                Insn::CondSel { op, cond, .. } => {
                    op != CselOp::Csneg && (cond >= 14 || x86_cc(cond, kind).is_some())
                }
                _ => false,
            };
            if writes_flags(&insn) {
                self.pending = None;
                self.saved = None;
                self.replay = None;
            } else if direct {
                self.restore_flags();
            } else if matches!(insn, Insn::Cbz { .. } | Insn::Tbz { .. }) {
                // settled by the instruction itself
            } else if reads_flags(&insn) || !matches!(insn_class(&insn), Class::Plain) {
                self.materialize();
            } else if !Self::keeps_flags(&insn) {
                self.save_flags();
            }
        }
        if writes_flags(&insn) {
            // CMP / CMN with an immediate only use rax: they can run again
            // wherever the flags are restored.
            self.flag_src = match insn {
                Insn::AddSubImm { flags: true, rd: Reg::Zr, rn, .. } => reg_index(rn).map(|i| (pc, word, insn, 1u32 << i)),
                _ => None,
            };
        }
        match insn {
            Insn::AddSubImm { sf, sub, flags, rd, rn, imm } => {
                let n = self.src(rn, Rax);
                let op = if sub { Alu::Sub } else { Alu::Add };
                if flags && sub && rd == Reg::Zr {
                    self.a.alu_ri(Alu::Cmp, sf, n, imm as i32);
                } else if flags {
                    self.binop_imm(op, sf, rd, n, imm as i32);
                } else {
                    // lea leaves the x86 flags (pending A64 flags) alone.
                    let d = self.host(rd).unwrap_or(Rax);
                    self.a.lea_m(sf, d, Mem::at(n, if sub { -(imm as i32) } else { imm as i32 }));
                    if d == Rax {
                        self.st(rd, Rax, sf);
                    }
                }
                if flags {
                    self.pending = Some(if sub { Kind::Sub } else { Kind::Add });
                }
            }
            Insn::AddSubShift { sf, sub, flags, rd, rn, rm, shift, amount }
                if flags || sub || shift != Shift::Lsl || amount > 3 =>
            {
                let m = self.shifted(sf, rm, shift, amount, false);
                let n = self.src(rn, Rax);
                if flags && sub && rd == Reg::Zr {
                    self.a.alu_rr(Alu::Cmp, sf, n, m);
                } else {
                    self.binop(if sub { Alu::Sub } else { Alu::Add }, sf, rd, n, m, !sub);
                }
                if flags {
                    self.pending = Some(if sub { Kind::Sub } else { Kind::Add });
                }
            }
            Insn::AddSubShift { sf, sub: false, flags: false, rd, rn, rm, shift: Shift::Lsl, amount } if amount <= 3 => {
                let m = self.src(rm, Rcx);
                let n = self.src(rn, Rax);
                let d = self.host(rd).unwrap_or(Rax);
                self.a.lea_m(sf, d, Mem { base: n, index: Some((m, amount)), disp: 0 });
                if d == Rax {
                    self.st(rd, Rax, sf);
                }
            }
            Insn::AddSubExt { sf, sub: false, flags: false, rd, rn, rm, ext, lsl } if lsl <= 3 => {
                self.ld(Rcx, rm);
                self.extend(Rcx, ext);
                self.ld(Rax, rn);
                self.a.lea_sib(sf, Rax, Rax, Rcx, lsl, 0);
                self.st(rd, Rax, sf);
            }
            Insn::AddSubExt { sf, sub, flags, rd, rn, rm, ext, lsl } if flags || sub || lsl > 3 => {
                self.ld(Rcx, rm);
                self.extend(Rcx, ext);
                if lsl > 0 {
                    self.a.shift_ri(Sh::Shl, true, Rcx, lsl);
                }
                self.ld(Rax, rn);
                self.a.alu_rr(if sub { Alu::Sub } else { Alu::Add }, sf, Rax, Rcx);
                self.st(rd, Rax, sf);
                if flags {
                    self.pending = Some(if sub { Kind::Sub } else { Kind::Add });
                }
            }
            Insn::LogicImm { sf, op, rd, rn, imm } => {
                let alu = match op {
                    LogicOp::And | LogicOp::Ands => Alu::And,
                    LogicOp::Orr => Alu::Or,
                    LogicOp::Eor => Alu::Xor,
                };
                let n = self.src(rn, Rax);
                let imm32 = if sf { i32::try_from(imm as i64).ok() } else { Some(imm as u32 as i32) };
                match (op == LogicOp::Ands && rd == Reg::Zr, imm32) {
                    (true, Some(i)) => self.a.test_ri(sf, n, i),
                    (true, None) => {
                        self.a.mov_ri(Rcx, imm);
                        self.a.test_rr(sf, n, Rcx);
                    }
                    (false, Some(i)) => self.binop_imm(alu, sf, rd, n, i),
                    (false, None) => {
                        self.a.mov_ri(Rcx, imm);
                        self.binop(alu, sf, rd, n, Rcx, true);
                    }
                }
                if op == LogicOp::Ands {
                    self.pending = Some(Kind::Logic);
                }
            }
            Insn::LogicShift { sf, op, invert, rd, rn, rm, shift, amount } => {
                let alu = match op {
                    LogicOp::And | LogicOp::Ands => Alu::And,
                    LogicOp::Orr => Alu::Or,
                    LogicOp::Eor => Alu::Xor,
                };
                if alu == Alu::Or && rn == Reg::Zr && amount == 0 && !invert {
                    // MOV from a register in the Cpu into a cached one: one load.
                    if let (Some(d), Some(i)) = (self.host(rd), reg_index(rm)) {
                        if self.cache[i].is_none() {
                            self.a.load(if sf { 3 } else { 2 }, d, R15, Self::slot(i));
                            return false;
                        }
                    }
                }
                let m = self.shifted(sf, rm, shift, amount, invert);
                if alu == Alu::Or && rn == Reg::Zr {
                    // MOV / MVN
                    match self.host(rd) {
                        Some(d) => self.a.mov_rr(sf, d, m),
                        None => self.st(rd, m, sf),
                    }
                } else {
                    let n = self.src(rn, Rax);
                    if op == LogicOp::Ands && rd == Reg::Zr {
                        self.a.test_rr(sf, n, m);
                    } else {
                        self.binop(alu, sf, rd, n, m, true);
                    }
                    if op == LogicOp::Ands {
                        self.pending = Some(Kind::Logic);
                    }
                }
            }
            Insn::MovWide { sf, op, rd, imm16, shift } => {
                let imm = (imm16 as u64) << shift;
                match op {
                    MovOp::Z => self.a.mov_ri(Rax, imm),
                    MovOp::N => self.a.mov_ri(Rax, if sf { !imm } else { !imm & 0xffff_ffff }),
                    MovOp::K => {
                        self.ld(Rax, rd);
                        self.a.mov_ri(Rcx, !(0xffffu64 << shift));
                        self.a.alu_rr(Alu::And, true, Rax, Rcx);
                        if imm != 0 {
                            self.a.mov_ri(Rcx, imm);
                            self.a.alu_rr(Alu::Or, true, Rax, Rcx);
                        }
                    }
                }
                self.st(rd, Rax, sf);
            }
            Insn::Adr { rd, imm, page } => {
                let base = if page { pc & !0xfff } else { pc };
                self.a.mov_ri(Rax, base.wrapping_add(imm as u64));
                self.st(rd, Rax, true);
            }
            Insn::Bitfield { sf, op: BfOp::Bfm, rd, rn, immr, imms } if native_atomics() => {
                // BFI / BFXIL: a field of rn into rd, the rest of rd kept.
                let size = if sf { 64u32 } else { 32 };
                let (r, s) = (immr as u32, imms as u32);
                let (width, src_lsb, dst_lsb) = if s >= r { (s - r + 1, r, 0) } else { (s + 1, 0, size - r) };
                self.ld(Rcx, rn);
                if src_lsb > 0 {
                    self.a.shift_ri(Sh::Shr, sf, Rcx, src_lsb as u8);
                }
                self.mask(Rcx, sf, width);
                if dst_lsb > 0 {
                    self.a.shift_ri(Sh::Shl, sf, Rcx, dst_lsb as u8);
                }
                let field = if width >= 64 { u64::MAX } else { ((1u64 << width) - 1) << dst_lsb };
                let keep = !field & if sf { u64::MAX } else { 0xffff_ffff };
                self.ld(Rax, rd);
                self.a.mov_ri(Rdx, keep);
                self.a.alu_rr(Alu::And, sf, Rax, Rdx);
                self.a.alu_rr(Alu::Or, sf, Rax, Rcx);
                self.st(rd, Rax, sf);
            }
            Insn::LoadExcl { size, rt, rn, .. } if native_atomics() => {
                // The monitor is the address, size and value (like the
                // interpreter); x86 loads already have acquire order.
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.load_m(size, Rax, m);
                self.a.lea_m(true, Rdx, m);
                self.a.store(3, R15, OFF_EXCL_ADDR, Rdx);
                self.a.store(3, R15, OFF_EXCL_V1, Rax);
                self.a.mov_ri(Rdx, size as u64 + 1);
                self.a.store(3, R15, OFF_EXCL_SIZE, Rdx);
                self.st(rt, Rax, true);
            }
            Insn::StoreExcl { size, rs, rt, rn, .. } if native_atomics() => {
                // Succeeds if the monitor is for this address and size and
                // memory still holds the value read: lock cmpxchg.
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.lea_m(true, Rdx, m);
                self.a.alu_rm(Alu::Cmp, true, Rdx, R15, OFF_EXCL_ADDR);
                let other_addr = self.a.jcc(Cc::Ne);
                self.a.mov_ri(Rax, size as u64 + 1);
                self.a.alu_rm(Alu::Cmp, true, Rax, R15, OFF_EXCL_SIZE);
                let other_size = self.a.jcc(Cc::Ne);
                self.ld(Rcx, rt);
                self.a.load(3, Rax, R15, OFF_EXCL_V1);
                self.a.lock_cmpxchg(size, Mem::at(Rdx, 0), Rcx);
                self.a.mov_ri(Rcx, 0); // leaves the flags
                self.a.setcc(Cc::Ne, Rcx);
                let done = self.a.jmp();
                self.a.bind(other_addr);
                self.a.bind(other_size);
                self.a.mov_ri(Rcx, 1);
                self.a.bind(done);
                self.a.mov_ri(Rax, crate::interp::EXCL_NONE);
                self.a.store(3, R15, OFF_EXCL_SIZE, Rax);
                self.st(rs, Rcx, false);
            }
            Insn::LoadExclPair { size, rt, rt2, rn } if native_atomics() => {
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.lea_m(true, Rdx, m);
                self.a.store(3, R15, OFF_EXCL_ADDR, Rdx);
                if size == 3 {
                    self.a.load(3, Rax, Rdx, 0);
                    self.a.load(3, Rcx, Rdx, 8);
                } else {
                    // Both 32-bit values in one load.
                    self.a.load(3, Rax, Rdx, 0);
                    self.a.mov_rr(true, Rcx, Rax);
                    self.a.shift_ri(Sh::Shr, true, Rcx, 32);
                    self.a.mov_rr(false, Rax, Rax);
                }
                self.a.store(3, R15, OFF_EXCL_V1, Rax);
                self.a.store(3, R15, OFF_EXCL_V2, Rcx);
                self.a.mov_ri(Rdx, size as u64 + 5);
                self.a.store(3, R15, OFF_EXCL_SIZE, Rdx);
                self.st(rt, Rax, true);
                self.st(rt2, Rcx, true);
            }
            Insn::StoreExclPair { size, rs, rt, rt2, rn } if native_atomics() => {
                // Like STXR: the monitor's address and size, then a compare
                // and swap of both values (cmpxchg / cmpxchg16b).
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.lea_m(true, Rax, m);
                self.a.alu_rm(Alu::Cmp, true, Rax, R15, OFF_EXCL_ADDR);
                let other_addr = self.a.jcc(Cc::Ne);
                self.a.mov_ri(Rcx, size as u64 + 5);
                self.a.alu_rm(Alu::Cmp, true, Rcx, R15, OFF_EXCL_SIZE);
                let other_size = self.a.jcc(Cc::Ne);
                if size == 3 {
                    // rdx:rax old, rcx:rbx new; rbx and rsi (address) saved.
                    self.ld(Rcx, rt2);
                    self.ld(Rdx, rt);
                    self.a.push(Rbx);
                    self.a.push(Rsi);
                    self.a.mov_rr(true, Rsi, Rax);
                    self.a.mov_rr(true, Rbx, Rdx);
                    self.a.load(3, Rax, R15, OFF_EXCL_V1);
                    self.a.load(3, Rdx, R15, OFF_EXCL_V2);
                    self.a.lock_cmpxchg16b(Mem::at(Rsi, 0));
                    self.a.mov_ri(Rcx, 0); // leaves the flags
                    self.a.setcc(Cc::Ne, Rcx);
                    self.a.pop(Rsi);
                    self.a.pop(Rbx);
                } else {
                    self.a.mov_rr(true, Rdx, Rax);
                    // new = rt | rt2 << 32 in rcx, old = v1 | v2 << 32 in rax
                    self.ld(Rax, rt);
                    self.a.mov_rr(false, Rax, Rax);
                    self.ld(Rcx, rt2);
                    self.a.shift_ri(Sh::Shl, true, Rcx, 32);
                    self.a.alu_rr(Alu::Or, true, Rcx, Rax);
                    self.a.load(3, Rax, R15, OFF_EXCL_V2);
                    self.a.shift_ri(Sh::Shl, true, Rax, 32);
                    self.a.alu_rm(Alu::Or, true, Rax, R15, OFF_EXCL_V1);
                    self.a.lock_cmpxchg(3, Mem::at(Rdx, 0), Rcx);
                    self.a.mov_ri(Rcx, 0);
                    self.a.setcc(Cc::Ne, Rcx);
                }
                let done = self.a.jmp();
                self.a.bind(other_addr);
                self.a.bind(other_size);
                self.a.mov_ri(Rcx, 1);
                self.a.bind(done);
                self.a.mov_ri(Rax, crate::interp::EXCL_NONE);
                self.a.store(3, R15, OFF_EXCL_SIZE, Rax);
                self.st(rs, Rcx, false);
            }
            Insn::Cas { size, rs, rt, rn } if native_atomics() => {
                // lock cmpxchg: rs gets the old value either way.
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.lea_m(true, Rdx, m);
                self.ld(Rax, rs);
                self.ld(Rcx, rt);
                self.a.lock_cmpxchg(size, Mem::at(Rdx, 0), Rcx);
                match size {
                    0 | 1 => self.a.movzx(size, Rax, Rax),
                    2 => self.a.mov_rr(false, Rax, Rax),
                    _ => {}
                }
                self.st(rs, Rax, true);
            }
            Insn::Atomic { size, op, rs, rt, rn } if native_atomics() => {
                // SWP: xchg; LDADD: lock xadd; the others a cmpxchg loop.
                // rt gets the old value, zero-extended.
                let (m, _) = self.address(rn, Addr::Offset(0));
                self.a.lea_m(true, Rdx, m);
                let at = Mem::at(Rdx, 0);
                let zext = |t: &mut Self, r: R| match size {
                    0 | 1 => t.a.movzx(size, r, r),
                    2 => t.a.mov_rr(false, r, r),
                    _ => {}
                };
                match op {
                    AtomicOp::Swp | AtomicOp::Add => {
                        self.ld(Rcx, rs);
                        if op == AtomicOp::Swp {
                            self.a.xchg_m(size, at, Rcx);
                        } else {
                            self.a.lock_xadd(size, at, Rcx);
                        }
                        zext(self, Rcx);
                        self.st(rt, Rcx, true);
                    }
                    _ => {
                        let signed = matches!(op, AtomicOp::Smax | AtomicOp::Smin);
                        let v = Mem::at(R15, OFF_VTMP);
                        self.ld(Rcx, rs);
                        match op {
                            AtomicOp::Clr => self.a.f7(2, true, Rcx), // not
                            AtomicOp::Smax | AtomicOp::Smin if size < 3 => self.a.movsx(size, true, Rcx, Rcx),
                            AtomicOp::Umax | AtomicOp::Umin => zext(self, Rcx),
                            _ => {}
                        }
                        self.a.store(3, R15, OFF_VTMP, Rcx);
                        self.a.load_m(size, Rax, at); // zero-extended
                        let top = self.a.pos();
                        if signed && size < 3 {
                            self.a.movsx(size, true, Rax, Rax);
                        }
                        self.a.mov_rr(true, Rcx, Rax);
                        match op {
                            AtomicOp::Clr => self.a.alu_rm(Alu::And, true, Rcx, R15, OFF_VTMP),
                            AtomicOp::Eor => self.a.alu_rm(Alu::Xor, true, Rcx, R15, OFF_VTMP),
                            AtomicOp::Set => self.a.alu_rm(Alu::Or, true, Rcx, R15, OFF_VTMP),
                            _ => {
                                // rcx = v; keep the old value where it wins.
                                self.a.load(3, Rcx, R15, OFF_VTMP);
                                self.a.alu_rr(Alu::Cmp, true, Rax, Rcx);
                                let cc = match op {
                                    AtomicOp::Smax => Cc::G,
                                    AtomicOp::Smin => Cc::L,
                                    AtomicOp::Umax => Cc::A,
                                    _ => Cc::B,
                                };
                                self.a.cmov(cc, true, Rcx, Rax);
                            }
                        }
                        let _ = v;
                        self.a.lock_cmpxchg(size, at, Rcx);
                        let again = self.a.jcc(Cc::Ne);
                        self.a.bind_to(again, top);
                        zext(self, Rax);
                        self.st(rt, Rax, true);
                    }
                }
            }
            Insn::AddSubCarry { sf, sub, flags, rd, rn, rm } => {
                // Flags are current in cpu.nzcv (ADC reads them). SBC is
                // rn + !rm + C: adc with rm inverted; x86 CF is then A64's C.
                self.a.load(2, Rdx, R15, OFF_NZCV);
                let n = self.src(rn, Rax);
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.ld(Rcx, rm);
                if sub {
                    self.a.f7(2, sf, Rcx); // not
                }
                self.a.bt_ri(Rdx, 29); // CF = C
                self.a.alu_rr(Alu::Adc, sf, Rax, Rcx);
                self.st(rd, Rax, sf);
                if flags {
                    self.pending = Some(Kind::Add);
                }
            }
            Insn::Bitfield { sf, op, rd, rn, immr, imms } if op != BfOp::Bfm => {
                let size = if sf { 64u32 } else { 32 };
                let (r, s) = (immr as u32, imms as u32);
                self.ld(Rax, rn);
                match (op, s >= r) {
                    (BfOp::Ubfm, true) => {
                        if r > 0 {
                            self.a.shift_ri(Sh::Shr, sf, Rax, r as u8);
                        }
                        self.mask(Rax, sf, s - r + 1);
                    }
                    (BfOp::Ubfm, false) => {
                        self.mask(Rax, sf, s + 1);
                        self.a.shift_ri(Sh::Shl, sf, Rax, (size - r) as u8);
                    }
                    (_, true) => {
                        let up = size - 1 - s;
                        if up > 0 {
                            self.a.shift_ri(Sh::Shl, sf, Rax, up as u8);
                        }
                        if up + r > 0 {
                            self.a.shift_ri(Sh::Sar, sf, Rax, (up + r) as u8);
                        }
                    }
                    (_, false) => {
                        let up = size - 1 - s;
                        if up > 0 {
                            self.a.shift_ri(Sh::Shl, sf, Rax, up as u8);
                            self.a.shift_ri(Sh::Sar, sf, Rax, up as u8);
                        }
                        self.a.shift_ri(Sh::Shl, sf, Rax, (size - r) as u8);
                    }
                }
                self.st(rd, Rax, sf);
            }
            Insn::Extr { sf, rd, rn, rm, lsb } => {
                self.ld(Rax, rm);
                if lsb > 0 {
                    self.ld(Rcx, rn);
                    self.a.shrd(sf, Rax, Rcx, lsb);
                }
                self.st(rd, Rax, sf);
            }
            Insn::ShiftVar { sf, op, rd, rn, rm } => {
                self.ld(Rax, rn);
                self.ld(Rcx, rm);
                let s = match op {
                    Shift::Lsl => Sh::Shl,
                    Shift::Lsr => Sh::Shr,
                    Shift::Asr => Sh::Sar,
                    Shift::Ror => Sh::Ror,
                };
                self.a.shift_cl(s, sf, Rax);
                self.st(rd, Rax, sf);
            }
            Insn::OneSrc { sf, op: OneOp::Rev16, rd, rn } => {
                // Bytes swapped in each 16-bit lane.
                let n = self.src(rn, Rax);
                self.a.mov_ri(Rdx, if sf { 0x00ff_00ff_00ff_00ff } else { 0x00ff_00ff });
                self.a.mov_rr(true, Rcx, n);
                self.a.shift_ri(Sh::Shr, sf, Rcx, 8);
                self.a.alu_rr(Alu::And, sf, Rcx, Rdx);
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.alu_rr(Alu::And, sf, Rax, Rdx);
                self.a.shift_ri(Sh::Shl, sf, Rax, 8);
                self.a.alu_rr(Alu::Or, sf, Rax, Rcx);
                self.st(rd, Rax, sf);
            }
            Insn::OneSrc { sf: true, op: OneOp::Rev32, rd, rn } => {
                // Bytes reversed in each 32-bit half.
                let n = self.src(rn, Rax);
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.bswap(true, Rax);
                self.a.shift_ri(Sh::Ror, true, Rax, 32);
                self.st(rd, Rax, true);
            }
            Insn::OneSrc { sf, op: OneOp::Rbit, rd, rn } => {
                // Bytes reversed, then nibbles, bit pairs and bits swapped.
                let n = self.src(rn, Rax);
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.bswap(sf, Rax);
                for (shift, mask) in [(4u8, 0x0f0f_0f0f_0f0f_0f0fu64), (2, 0x3333_3333_3333_3333), (1, 0x5555_5555_5555_5555)] {
                    let mask = if sf { mask } else { mask & 0xffff_ffff };
                    self.a.mov_ri(Rdx, mask);
                    self.a.mov_rr(true, Rcx, Rax);
                    self.a.shift_ri(Sh::Shr, sf, Rax, shift);
                    self.a.alu_rr(Alu::And, sf, Rax, Rdx);
                    self.a.alu_rr(Alu::And, sf, Rcx, Rdx);
                    self.a.shift_ri(Sh::Shl, sf, Rcx, shift);
                    self.a.alu_rr(Alu::Or, sf, Rax, Rcx);
                }
                self.st(rd, Rax, sf);
            }
            Insn::OneSrc { sf, op: op @ (OneOp::Rev64 | OneOp::Rev32 | OneOp::Clz), rd, rn }
                if op != OneOp::Rev32 || !sf =>
            {
                self.ld(Rax, rn);
                match op {
                    OneOp::Clz => self.a.f3_0f(0xbd, sf, Rax, Rax),
                    _ => self.a.bswap(sf, Rax),
                }
                self.st(rd, Rax, sf);
            }
            Insn::Div { sf, signed, rd, rn, rm } => {
                // A64: x / 0 = 0 and MIN / -1 = MIN; x86 would trap on both.
                let m = self.src(rm, Rcx);
                let n = self.src(rn, Rax);
                if n != Rax {
                    self.a.mov_rr(true, Rax, n);
                }
                self.a.test_rr(sf, m, m);
                let zero = self.a.jcc(Cc::E);
                let mut neg = None;
                if signed {
                    self.a.alu_ri(Alu::Cmp, sf, m, -1);
                    neg = Some(self.a.jcc(Cc::E));
                    self.a.cqo(sf);
                    self.a.f7(7, sf, m);
                } else {
                    self.a.alu_rr(Alu::Xor, false, Rdx, Rdx);
                    self.a.f7(6, sf, m);
                }
                let done = self.a.jmp();
                if let Some(neg) = neg {
                    self.a.bind(neg);
                    self.a.f7(3, sf, Rax);
                    let d2 = self.a.jmp();
                    self.a.bind(zero);
                    self.a.alu_rr(Alu::Xor, false, Rax, Rax);
                    self.a.bind(d2);
                } else {
                    self.a.bind(zero);
                    self.a.alu_rr(Alu::Xor, false, Rax, Rax);
                }
                self.a.bind(done);
                self.st(rd, Rax, sf);
            }
            Insn::CondCmp { sf, sub, rn, rhs, nzcv, cond } => {
                // Flags were made current above (CCMP reads them).
                let n = self.src(rn, Rax);
                let other = if cond >= 14 {
                    None
                } else {
                    self.cond(cond);
                    Some(self.a.jcc(Cc::Ae))
                };
                // CCMN adds: into a copy, never into the guest register.
                let n = if sub || n == Rax {
                    n
                } else {
                    self.a.mov_rr(true, Rdx, n);
                    Rdx
                };
                let op = if sub { Alu::Cmp } else { Alu::Add };
                match rhs {
                    CcmpRhs::Imm(i) => self.a.alu_ri(op, sf, n, i as i32),
                    CcmpRhs::Reg(r) => {
                        let m = self.src(r, Rcx);
                        self.a.alu_rr(op, sf, n, m);
                    }
                }
                self.emit_flags(if sub { Kind::Sub } else { Kind::Add });
                if let Some(other) = other {
                    let done = self.a.jmp();
                    self.a.bind(other);
                    self.a.mov_ri(Rax, (nzcv as u64) << 28);
                    self.a.store(2, R15, OFF_NZCV, Rax);
                    self.a.bind(done);
                }
            }
            Insn::MulAdd { sf, sub, rd, rn, rm, ra } => {
                self.ld(Rax, rn);
                self.ld(Rcx, rm);
                self.a.imul_rr(sf, Rax, Rcx);
                if ra == Reg::Zr && !sub {
                    self.st(rd, Rax, sf);
                } else {
                    self.ld(Rdx, ra);
                    self.a.alu_rr(if sub { Alu::Sub } else { Alu::Add }, sf, Rdx, Rax);
                    self.st(rd, Rdx, sf);
                }
            }
            Insn::MulLong { signed, sub, rd, rn, rm, ra } => {
                self.ld(Rax, rn);
                self.ld(Rcx, rm);
                if signed {
                    self.a.movsx(2, true, Rax, Rax);
                    self.a.movsx(2, true, Rcx, Rcx);
                } else {
                    self.a.mov_rr(false, Rax, Rax);
                    self.a.mov_rr(false, Rcx, Rcx);
                }
                self.a.imul_rr(true, Rax, Rcx);
                self.ld(Rdx, ra);
                self.a.alu_rr(if sub { Alu::Sub } else { Alu::Add }, true, Rdx, Rax);
                self.st(rd, Rdx, true);
            }
            Insn::MulHigh { signed, rd, rn, rm } => {
                self.ld(Rax, rn);
                self.ld(Rcx, rm);
                self.a.f7(if signed { 5 } else { 4 }, true, Rcx);
                self.st(rd, Rdx, true);
            }
            Insn::CondSel { sf, op, rd, rn, rm, cond } => {
                // rax = the rm side (csinc/csinv/csneg applied), rdx = rn.
                let direct = self.pending.and_then(|k| x86_cc(cond, k));
                self.ld(Rax, rm);
                if op == CselOp::Csneg {
                    self.a.f7(3, sf, Rax); // neg changes flags: only without direct use
                }
                let cc = match direct {
                    _ if cond >= 14 => None,
                    Some(cc) => Some(cc.not()),
                    None => {
                        self.cond(cond); // rdx, rcx
                        Some(Cc::Ae)
                    }
                };
                match op {
                    CselOp::Csinc => self.a.lea(Rax, Rax, 1), // no flags touched
                    CselOp::Csinv => self.a.f7(2, sf, Rax),   // not: no flags touched
                    _ => {}
                }
                self.ld(Rdx, rn);
                if let Some(cc) = cc {
                    self.a.cmov(cc, sf, Rdx, Rax); // condition false: rm side
                }
                self.st(rd, Rdx, sf);
            }
            Insn::Mem { size, op, rt, rn, addr } => {
                let (m, post) = self.address(rn, addr);
                if op == MemOp::Store {
                    let v = self.src(rt, Rax);
                    self.a.store_m(size, m, v);
                } else {
                    self.load_into(rt, size, op, m);
                }
                self.post_index(rn, m, post);
            }
            Insn::Pair { size, op, rt, rt2, rn, addr } => {
                let (m, post) = self.address(rn, addr);
                let m2 = Mem { disp: m.disp + (1 << size), ..m };
                if op == MemOp::Store {
                    let v = self.src(rt, Rax);
                    self.a.store_m(size, m, v);
                    let v2 = self.src(rt2, Rdx);
                    self.a.store_m(size, m2, v2);
                } else if rt == rn {
                    // ldp x0, x1, [x0]: the second load still needs the base.
                    self.load_into(rt2, size, op, m2);
                    self.load_into(rt, size, op, m);
                } else {
                    self.load_into(rt, size, op, m);
                    self.load_into(rt2, size, op, m2);
                }
                self.post_index(rn, m, post);
            }
            Insn::LoadLiteral { size, signed, rt, offset } => {
                self.a.mov_ri(Rcx, pc.wrapping_add(offset as u64));
                if signed {
                    self.a.load_sx(2, true, Rax, Rcx, 0);
                } else {
                    self.a.load(size, Rax, Rcx, 0);
                }
                self.st(rt, Rax, true);
            }
            // DMB / DSB ISH (and SY): only a later load passing an earlier
            // store needs stopping on x86 (no non-temporal stores here).
            Insn::Barrier if old_fences() => self.a.mfence(),
            Insn::Barrier => self.a.full_fence(),
            Insn::AcqRel { size, store, rt, rn } => {
                let b = self.src(rn, Rcx);
                if store {
                    // STLR then LDAR stay in order on A64 (sequentially
                    // consistent release / acquire): an xchg store, as
                    // compilers emit for seq_cst stores (a full barrier).
                    let v = self.src(rt, Rax);
                    if old_fences() {
                        self.a.store(size, b, 0, v);
                        self.a.mfence();
                    } else {
                        if v != Rax {
                            self.a.mov_rr(true, Rax, v);
                        }
                        self.a.xchg_m(size, Mem::at(b, 0), Rax);
                    }
                } else {
                    // An x86 load already has acquire order.
                    match self.host(rt) {
                        Some(h) => self.a.load(size, h, b, 0),
                        None => {
                            self.a.load(size, Rax, b, 0);
                            self.st(rt, Rax, true);
                        }
                    }
                }
            }
            Insn::Nop | Insn::Prefetch => {}
            Insn::B { offset, link: true } if self.inline.call(pc).is_some() => {
                // Inlined: x30 set, on to the callee's code in this region.
                // Flags do not survive calls (ABI), as for a real call.
                self.pending = None;
                self.saved = None;
                self.replay = None;
                self.a.mov_ri(Rax, pc + 4);
                self.st(Reg::X(30), Rax, true);
                self.exit_last(pc.wrapping_add(offset as u64));
                return true;
            }
            Insn::B { offset, link: true } if native_calls() => {
                // Flags do not survive calls (ABI).
                self.pending = None;
                self.saved = None;
                self.replay = None;
                self.a.mov_ri(Rax, pc + 4);
                self.st(Reg::X(30), Rax, true);
                self.write_back();
                let target = pc.wrapping_add(offset as u64);
                let to_target = self.native_call(pc + 4, Some(target));
                self.cold.push((to_target, Cold::Link(target)));
                return true;
            }
            Insn::B { offset, link } => {
                if link {
                    self.a.mov_ri(Rax, pc + 4);
                    self.st(Reg::X(30), Rax, true);
                }
                self.exit_last(pc.wrapping_add(offset as u64));
                return true;
            }
            Insn::BCond { offset, cond } => {
                let target = pc.wrapping_add(offset as u64);
                if cond >= 14 {
                    self.exit_last(target);
                } else {
                    let cc = match self.pending.and_then(|k| x86_cc(cond, k)) {
                        Some(cc) => cc,
                        None => {
                            self.cond(cond);
                            Cc::B
                        }
                    };
                    self.branch(cc, pc + 4, target);
                }
                return true;
            }
            Insn::Cbz { sf, nonzero, rt, offset } => {
                // test changes the x86 flags (and emit_flags uses rax): settle
                // pending flags first, if a target can still read them.
                self.settle_before_test(pc, offset);
                let r = self.src(rt, Rax);
                self.a.test_rr(sf, r, r);
                self.branch(if nonzero { Cc::Ne } else { Cc::E }, pc + 4, pc.wrapping_add(offset as u64));
                return true;
            }
            Insn::Tbz { nonzero, rt, bit, offset } => {
                self.settle_before_test(pc, offset);
                let r = self.src(rt, Rax);
                self.a.bt_ri(r, bit);
                self.branch(if nonzero { Cc::B } else { Cc::Ae }, pc + 4, pc.wrapping_add(offset as u64));
                return true;
            }
            Insn::BranchReg { rn, link } => {
                // Flags do not survive calls and returns (ABI); BR may need them.
                let is_ret = !link && rn == Reg::X(30);
                if let (true, Some(cont)) = (is_ret, self.inline.ret(pc)) {
                    // The return of an inlined callee: on in this region when
                    // x30 still holds the call's return address.
                    self.pending = None;
                    self.saved = None;
                    self.replay = None;
                    let x = self.src(Reg::X(30), Rcx);
                    self.a.mov_ri(Rax, cont);
                    self.a.alu_rr(Alu::Cmp, true, x, Rax);
                    let other = self.a.jcc(Cc::Ne);
                    self.exit_to(cont);
                    self.a.bind(other);
                }
                if link || is_ret {
                    self.pending = None;
                    self.saved = None;
                    self.replay = None;
                } else {
                    self.materialize();
                }
                self.ld(Rcx, rn);
                if link {
                    self.a.mov_ri(Rax, pc + 4);
                    self.st(Reg::X(30), Rax, true);
                }
                self.write_back();
                self.a.store(3, R15, OFF_PC, Rcx);
                if link && native_calls() {
                    let to_target = self.native_call(pc + 4, None);
                    self.cold.push((to_target, Cold::Lookup));
                    return true;
                }
                if is_ret && native_calls() {
                    // The return address of the innermost open native call
                    // (-1 at the frame of a region entry): x86 ret if it
                    // matches, predicted by the CPU's return stack.
                    self.a.alu_rm(Alu::Cmp, true, Rcx, Rsp, 8);
                    let other = self.a.jcc(Cc::Ne);
                    self.a.ret_imm(8);
                    self.a.bind(other);
                }
                self.lookup_rcx();
                return true;
            }
            Insn::Svc { imm } if inline_svc(imm) => {
                // Direct call of the SVC's handler: the Cpu current, then
                // every register reloaded (the handler may change any).
                self.materialize();
                self.write_back();
                self.store_globals();
                self.a.mov_ri(Rax, pc + 4);
                self.a.store(3, R15, OFF_PC, Rax);
                self.a.mov_rr(true, Rdi, R15);
                self.a.mov_ri(Rsi, imm as u64);
                self.a.mov_ri(Rax, svc_inline as *const () as usize as u64);
                self.a.call_r(Rax);
                self.a.test_rr(true, Rax, Rax);
                let f = self.a.jcc(Cc::Ne);
                self.exits_mem.push(f);
                self.load_globals();
                self.load_cached();
                // Like a call: no guest register is known any more.
                self.sclean = 0;
                self.dclean = 0;
            }
            Insn::Svc { imm } => {
                self.exit_status(pc + 4, STATUS_SVC | (imm as u64) << 16);
                return true;
            }
            Insn::Mrs { rt, reg: SysReg::TpidrEl0 } => {
                // Thread pointer reads (il2cpp's thread statics): a plain load.
                self.a.load(3, Rax, R15, OFF_TPIDR);
                self.st(rt, Rax, true);
            }
            Insn::IcInvalidate { .. } => {
                // The interpreter records the address; the dispatcher drops
                // the translations of that line before going on.
                self.call_helper(pc, word);
                self.exit_status(pc + 4, STATUS_IC);
                return true;
            }
            Insn::Undefined(_) => {
                self.exit_status(pc, STATUS_UNDEFINED);
                return true;
            }
            _ => {
                if !self.fp_insn(pc, word, insn) {
                    if std::env::var_os("NYAN_TRACE_HELPER").is_some() {
                        eprintln!("nyan: interpreter for {word:#010x} at {pc:#x}: {:?}", decode(word));
                    }
                    self.call_helper(pc, word);
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `code` translated and interpreted with the same start state and
    /// checks that both end identical.
    fn both(code: &[u32], args: &[u64]) -> Cpu {
        both_stack(code, args, 512, false)
    }

    /// `both` with guest stacks of `words` 64-bit words. `calls`: NZCV is
    /// not compared (flags do not survive calls and returns in the A64
    /// procedure call standard, and the translator drops them there).
    fn both_stack(code: &[u32], args: &[u64], words: usize, calls: bool) -> Cpu {
        let mut stack_a = vec![0u64; words];
        let mut stack_b = vec![0u64; words];
        let mut a = Cpu::default();
        a.x[..args.len()].copy_from_slice(args);
        a.pc = code.as_ptr() as u64;
        let mut b = a.clone();
        a.sp = stack_a.as_mut_ptr() as u64 + 8 * words as u64;
        b.sp = stack_b.as_mut_ptr() as u64 + 8 * words as u64;
        assert_eq!(unsafe { a.run(1_000_000) }, Stop::Svc(0));
        let mut jit = Jit::with_capacity(1 << 20);
        assert_eq!(unsafe { jit.run(&mut b) }, Stop::Svc(0));
        b.sp = b.sp - stack_b.as_ptr() as u64 + stack_a.as_ptr() as u64;
        b.flag_save = a.flag_save; // translator scratch, not guest state
        b.table = a.table;
        b.vtmp = a.vtmp;
        (b.host_sp, b.host_limit) = (a.host_sp, a.host_limit);
        if calls {
            b.nzcv = a.nzcv;
        }
        assert_eq!(format!("{a:x?}"), format!("{b:x?}"));
        b
    }

    const SVC: u32 = 0xd400_0001;

    #[test]
    fn exclusive_pairs() {
        // ldxp x1, x2, [x0]; add x1, #1; add x2, #2; stxp w3, x1, x2, [x0];
        // ldxp w4, w5, [x0]; add w4, #3; stxp w6, w4, w5, [x0];
        // stxp w7, x1, x2, [x0] (no monitor: fails)
        #[repr(align(16))]
        struct Buf([u64; 4]);
        let code = [0xc87f_0801, 0x9100_0421, 0x9100_0842, 0xc823_0801, 0x887f_1404, 0x1100_0c84, 0x8826_1404, 0xc827_0801, SVC];
        let init = [0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888, 0, 0];
        let (mut ma, mut mb) = (Buf(init), Buf(init));
        let mut a = Cpu::default();
        a.pc = code.as_ptr() as u64;
        let mut b = a.clone();
        a.x[0] = ma.0.as_mut_ptr() as u64;
        b.x[0] = mb.0.as_mut_ptr() as u64;
        assert_eq!(unsafe { a.run(1000) }, Stop::Svc(0));
        let mut jit = Jit::with_capacity(1 << 20);
        assert_eq!(unsafe { jit.run(&mut b) }, Stop::Svc(0));
        assert_eq!(ma.0, mb.0);
        for i in 1..8 {
            assert_eq!(a.x[i], b.x[i], "x{i}");
        }
        assert_eq!((b.x[3], b.x[6], b.x[7]), (0, 0, 1));
        assert_eq!(mb.0[..2], [0x1111_2222_3333_4448, 0x5555_6666_7777_888a]);
    }

    // Inlined calls (NYAN_INLINE=0 runs them as normal native calls, which
    // must give the same results).

    #[test]
    fn inline_leaf_in_a_loop() {
        // 100 times x0 = add3(x2); x2 = x0.
        let code = [
            0xd280_0002, 0xd280_0c83, 0xaa02_03e0, 0x9400_0005, 0xaa00_03e2, 0xf100_0463, 0x54ff_ff81, SVC,
            0x9100_0c00, 0xd65f_03c0,
        ];
        assert_eq!(both_stack(&code, &[0], 512, true).x[0], 300);
    }

    #[test]
    fn inline_callee_with_a_call_and_two_sites() {
        // f saves x29 / x30, calls g (+2), adds 1; called once: 5 -> 8.
        let code = [
            0xd280_00a0, 0x9400_0004, 0xd503_201f, 0xd503_201f, SVC, 0xa9bf_7bfd, 0x9400_0004, 0xa8c1_7bfd,
            0x9100_0400, 0xd65f_03c0, 0x9100_0800, 0xd65f_03c0,
        ];
        assert_eq!(both_stack(&code, &[0], 512, true).x[0], 8);
        // The same callee from two places: 1 -> 2 -> 4, + 100.
        let code = [0xd280_0020, 0x9400_0004, 0x9400_0003, 0x9101_9000, SVC, 0xd37f_f800, 0xd65f_03c0];
        assert_eq!(both_stack(&code, &[0], 512, true).x[0], 104);
    }

    #[test]
    fn inline_callee_with_branches_and_two_returns() {
        // f(x) = x == 0 ? 42 : x + 1; x1 = f(0), x0 = f(7).
        let code = [
            0xd280_0000, 0x9400_0005, 0xaa00_03e1, 0xd280_00e0, 0x9400_0002, SVC, 0xb400_0060, 0x9100_0400,
            0xd65f_03c0, 0xd280_0540, 0xd65f_03c0,
        ];
        let b = both_stack(&code, &[0], 512, true);
        assert_eq!((b.x[0], b.x[1]), (8, 42));
    }

    #[test]
    fn inline_callee_before_its_caller() {
        // b main; f: x0 += 5; ret; main: x0 = 1; bl f; bl f
        let code = [0x1400_0003, 0x9100_1400, 0xd65f_03c0, 0xd280_0020, 0x97ff_fffd, 0x97ff_fffc, SVC];
        assert_eq!(both_stack(&code, &[0], 512, true).x[0], 11);
    }

    #[test]
    fn release_stores_and_barriers() {
        // sub sp, #16; stlr x1, [sp]; dmb ish; ldar x2, [sp]; stlrb w3, [sp];
        // ldr x4, [sp]; add sp, #16
        let code = [0xd100_43ff, 0xc89f_ffe1, 0xd503_3bbf, 0xc8df_ffe2, 0x089f_ffe3, 0xf940_03e4, 0x9100_43ff, SVC];
        let b = both(&code, &[0, 0x1122_3344_5566_7788, 0, 0xab]);
        assert_eq!(b.x[2], 0x1122_3344_5566_7788);
        assert_eq!(b.x[4], 0x1122_3344_5566_77ab);
        assert_eq!(b.x[1], 0x1122_3344_5566_7788); // the source register kept
    }

    #[test]
    fn lse_atomics() {
        // str x0, [sp, #-16]!; ldadd x1, x2, [sp]; ldsmax w3, w4, [sp];
        // ldclr x5, x6, [sp]; swpal x7, x8, [sp]; cas x9, x10, [sp];
        // ldaddb w11, w12, [sp]; ldr x13, [sp]; add sp, sp, #16
        let code = [
            0xf81f_0fe0, 0xf821_03e2, 0xb823_43e4, 0xf825_13e6, 0xf8e7_83e8, 0xc8a9_7fea, 0x382b_03ec, 0xf940_03ed,
            0x9100_43ff, SVC,
        ];
        let args = [
            0x8000_0000_7fff_fff0,
            0x10,
            0,
            0x8000_0001,
            0,
            0xff,
            0,
            0x1234_5678_9abc_def0,
            0,
            0x1234_5678_9abc_def0,
            0x5555,
            0x81,
        ];
        let b = both(&code, &args);
        assert_eq!(b.x[2], 0x8000_0000_7fff_fff0);
        assert_eq!(b.x[4], 0x8000_0000); // the old low word
        assert_eq!(b.x[9], 0x1234_5678_9abc_def0); // CAS matched
    }

    #[test]
    fn loop_and_flags() {
        let code = [0xd280_0001, 0x8b00_0021, 0xf100_0400, 0x54ff_ffc1, 0xaa01_03e0, SVC];
        assert_eq!(both(&code, &[100]).x[0], 5050);
    }

    #[test]
    fn calls_and_stack() {
        let code = [0xa9bf_7bfd, 0x9400_0003, 0xa8c1_7bfd, SVC, 0xd37d_f000, 0xd65f_03c0];
        assert_eq!(both(&code, &[7]).x[0], 56);
    }

    // Native calls (BL / BLR as x86 call, RET as x86 ret when the return
    // address matches); programs assembled with clang.

    #[test]
    fn native_calls_recursive() {
        // fib(n), recursive with a frame per call.
        let code = [
            0x9400_0002, SVC, 0xf100_081f, 0x5400_01a3, 0xa9be_7bfd, 0xf900_0bf3, 0xaa00_03f3, 0xd100_0400,
            0x97ff_fffa, 0xf900_0fe0, 0xd100_0a60, 0x97ff_fff7, 0xf940_0fe1, 0x8b01_0000, 0xf940_0bf3,
            0xa8c2_7bfd, 0xd65f_03c0,
        ];
        assert_eq!(both_stack(&code, &[18], 512, true).x[0], 2584);
    }

    #[test]
    fn native_calls_deeper_than_their_stack() {
        // sum(n) = n + sum(n - 1): 6000 open calls, more than NATIVE_STACK holds.
        let code = [
            0x9400_0002, SVC, 0xb400_00c0, 0xa9bf_7be0, 0xd100_0400, 0x97ff_fffd, 0xa8c1_7be1, 0x8b01_0000,
            0xd65f_03c0,
        ];
        assert_eq!(both_stack(&code, &[6000], 1 << 16, true).x[0], 6000 * 6001 / 2);
    }

    #[test]
    fn native_call_returning_elsewhere() {
        // The callee moves its return address one instruction on.
        let code = [0x9400_0004, 0x9100_2800, 0x9101_9000, SVC, 0x9100_13de, 0xd65f_03c0];
        assert_eq!(both(&code, &[1]).x[0], 101);
        // BLR.
        let code = [0x1000_0088, 0xd63f_0100, 0x9100_0400, SVC, 0x9100_1400, 0xd65f_03c0];
        assert_eq!(both(&code, &[3]).x[0], 9);
    }

    #[test]
    fn native_calls_left_open() {
        // 10000 times: f calls g, g returns straight to f's caller, so f's
        // and g's native calls stay open (like longjmp).
        let code = [
            0xd284_e214, 0x9400_0004, 0xf100_0694, 0x54ff_ffc1, SVC, 0xaa1e_03e9, 0x9400_0003, 0x910f_a000,
            0xd65f_03c0, 0x9100_0400, 0xaa09_03fe, 0xd65f_03c0,
        ];
        assert_eq!(both(&code, &[0]).x[0], 10000);
    }

    #[test]
    fn loop_entered_at_its_condition() {
        // b 2f; 1: add x1, x1, x0; subs x0, x0, #1; 2: add x2, x2, #1; b.ne 1b; svc
        // The flags of subs reach b.ne through a copy of the block at 2.
        let code = [0x1400_0003, 0x8b00_0021, 0xf100_0400, 0x9100_0442, 0x54ff_ffa1, SVC];
        let c = both(&code, &[100]);
        assert_eq!((c.x[1], c.x[2]), (5050, 101));
    }

    #[test]
    fn compare_replayed_after_flag_destroying_insn() {
        // cmn x1, #12; add x3, x3, #1 (x86 add destroys the flags); cset x4, eq;
        // cset x5, cs; cset x6, mi; cset x7, vs: the compare runs again.
        let code = [0xb100_303f, 0x9100_0463, 0x9a9f_17e4, 0x9a9f_37e5, 0x9a9f_57e6, 0x9a9f_77e7, SVC];
        for x1 in [(-12i64) as u64, (-13i64) as u64, 0, 0x7fff_ffff_ffff_fff8, u64::MAX] {
            let c = both(&code, &[0, x1]);
            assert_eq!(c.x[4], (x1.wrapping_add(12) == 0) as u64, "eq for {x1:#x}");
        }
        // cmp x0, #5; add x0, x0, #1 (writes the compare's source); cset x4, eq;
        // cset x5, cs: the flags must come from before the add.
        let code = [0xf100_141f, 0x9100_0400, 0x9a9f_17e4, 0x9a9f_37e5, SVC];
        for x0 in [5u64, 4, 6, u64::MAX] {
            let c = both(&code, &[x0]);
            assert_eq!((c.x[4], c.x[5]), ((x0 == 5) as u64, (x0 >= 5) as u64), "x0 = {x0}");
        }
        // cmp x0, #5; add x3, x3, #1; b.ne 1f; add x2, x2, #1; 1: svc
        let code = [0xf100_141f, 0x9100_0463, 0x5400_0041, 0x9100_0442, SVC];
        for x0 in [5u64, 7] {
            assert_eq!(both(&code, &[x0]).x[2], (x0 == 5) as u64);
        }
    }

    #[test]
    fn fmin_fmax_of_equal_operands() {
        // fmin / fmax / fminnm / fmaxnm d, and fmin / fmax s, of x0 and x1.
        let code = [
            0x9e67_0000, 0x9e67_0021, 0x1e61_5802, 0x1e61_4803, 0x1e61_7804, 0x1e61_6805, 0x1e27_0006, 0x1e27_0027,
            0x1e27_58c8, 0x1e27_48c9, SVC,
        ];
        let neg0 = 1u64 << 63; // -0.0 as double
        let neg0s = 1u64 << 31; // -0.0 as single (low word)
        for (a, b) in [(0, neg0), (neg0, 0), (0, neg0s), (neg0s, 0), (0x3ff8_0000_3fc0_0000, 0x3ff8_0000_3fc0_0000)] {
            let c = both(&code, &[a, b]);
            if a | b == neg0 {
                assert_eq!((c.v[2][0], c.v[3][0], c.v[4][0], c.v[5][0]), (neg0, 0, neg0, 0), "double +0 / -0");
            }
            if a | b == neg0s {
                assert_eq!((c.v[8][0], c.v[9][0]), (neg0s, 0), "single +0 / -0");
            }
        }
    }

    #[test]
    fn division_edges_and_ccmp() {
        let code = [
            0x9ac2_0c23, // sdiv x3, x1, x2
            0x9ac2_0824, // udiv x4, x1, x2
            0x1ac2_0c25, // sdiv w5, w1, w2
            0x1ac2_0826, // udiv w6, w1, w2
            0xf100_043f, // cmp x1, #1
            0xfa42_1824, // ccmp x1, x2, #4, ne
            0x9a9f_17e7, // cset x7, eq
            0xba41_0848, // ccmn x2, #1, #8, eq
            0x9a9f_57e8, // cset x8, mi... (csinc x8, xzr, xzr, pl)
            SVC,
        ];
        for (a, b) in [(7, 0), (i64::MIN as u64, u64::MAX), (0x8000_0000, 0xffff_ffff), (100, 7), (1, 1), (u64::MAX, 3)] {
            both(&code, &[0, a, b]);
        }
    }

    /// Random instruction sequences: the translator must end exactly where the
    /// interpreter ends. Words are random; only those that decode to
    /// register-only instructions are kept, plus forward conditional branches
    /// (to exercise flags across blocks).
    #[test]
    fn fuzz_against_interpreter() {
        // NYAN_FUZZ=<rounds>[,<seed>] for longer runs.
        let opt = std::env::var("NYAN_FUZZ").unwrap_or_default();
        let mut it = opt.split(',');
        let rounds: usize = it.next().and_then(|r| r.parse().ok()).unwrap_or(3000);
        let mut seed: u64 = it.next().and_then(|r| r.parse().ok()).unwrap_or(0x1234_5678_9abc_def0);
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut checked = 0;
        for round in 0..rounds {
            // Both NaN modes; the translator reads the mode when it translates.
            crate::fp::set_exact_nan(round % 2 == 1);
            let len = 4 + (rnd() % 24) as usize;
            let mut code: Vec<u32> = Vec::new();
            while code.len() < len {
                let w = rnd() as u32;
                let insn = decode(w);
                let ok = match insn {
                    Insn::AddSubImm { .. }
                    | Insn::AddSubShift { .. }
                    | Insn::AddSubExt { .. }
                    | Insn::AddSubCarry { .. }
                    | Insn::LogicImm { .. }
                    | Insn::LogicShift { .. }
                    | Insn::MovWide { .. }
                    | Insn::Bitfield { .. }
                    | Insn::Extr { .. }
                    | Insn::ShiftVar { .. }
                    | Insn::Div { .. }
                    | Insn::OneSrc { .. }
                    | Insn::MulAdd { .. }
                    | Insn::MulLong { .. }
                    | Insn::MulHigh { .. }
                    | Insn::CondSel { .. }
                    | Insn::CondCmp { .. } => true,
                    _ => false,
                };
                // x28 is the base and x27 the index of the memory operations.
                let mut keeps_base = true;
                each_reg(&insn, &mut |r, written| {
                    // x28 holds a buffer address that differs between the runs.
                    if r == Reg::X(28) || (written && r == Reg::X(27)) {
                        keeps_base = false;
                    }
                });
                if ok && keeps_base {
                    code.push(w);
                }
                // Sometimes a floating-point / SIMD instruction.
                if rnd() % 2 == 0 {
                    let (fixed, free) = match rnd() % 60 {
                        59 => (0x0ee0_e000, 0x401f_03ff), // PMULL (2) of 64-bit lanes
                        58 => (0x0e20_2800, 0x60c0_53ff), // SADDLP / UADDLP / SADALP / UADALP, RBIT, CNT ...
                        57 => (0x5ee0_0400, 0x201f_fbff), // scalar three same, 64-bit (CMxx ...)
                        56 => (0x0f08_0400, 0x6007_ffff), // shifts by immediate of bytes
                        55 => (0x0f00_0000, 0x60ff_f7ff), // by element (integer MUL / MLA / MLS ...)
                        54 => (0x5f80_1000, 0x007f_4bff), // FMLA / FMLS (scalar, by element)
                        53 => (0x0e21_2800, 0x60c0_f3ff), // two-misc narrow / SHLL (SQXTN, UQXTN, SQXTUN ...)
                        52 => (0x0f00_8400, 0x407f_0bff), // SHRN / RSHRN (2)
                        51 => (0x4ee1_b800, 0x2000_03ff), // FCVTZS / FCVTZU (vector, double)
                        50 => (0x5ea1_b800, 0x2040_03ff), // FCVTZS / FCVTZU (scalar, SIMD register)
                        49 => (0x0e30_0800, 0x60c1_f3ff), // across lanes (ADDLV, MAXV / MINV, ADDV)
                        48 => (0x0e20_0800, 0x60c0_73ff), // two-misc low opcodes (REV, CNT, ...)
                        47 => (0x0e20_0000, 0x60df_f3ff), // three different (widening / narrowing)
                        46 => (0x0e20_0400, 0x60df_fbff), // integer three same (min / max / saturating ...)
                        45 => (0x0e00_2c00, 0x401f_13ff), // UMOV / SMOV
                        44 => (0x0e21_6800, 0x4040_13ff), // FCVTL / FCVTN (2)
                        43 => (0x2ea1_f800, 0x4040_03ff), // FSQRT (vector)
                        42 => (0x0e21_8800, 0x60c0_13ff), // FRINTN / M / P / Z / A / X / I (vector)
                        41 => (0x0f00_1400, 0x6007_e3ff), // ORR / BIC (vector, immediate)
                        40 => (0x0e20_8c00, 0x60df_03ff), // CMTST / CMEQ
                        39 => (0x0e20_3400, 0x60df_0bff), // CMGT / CMGE / CMHI / CMHS
                        38 => (0x0e20_8800, 0x60c0_33ff), // CMxx against zero (integer)
                        37 => (0x5ef1_b800, 0x0000_03ff), // ADDP (scalar)
                        36 => (0x0e20_bc00, 0x40df_03ff), // ADDP (vector)
                        35 => (0x7e30_d800, 0x0040_03ff), // FADDP (scalar)
                        34 => (0x0e21_d800, 0x6040_03ff), // SCVTF / UCVTF (vector)
                        33 => (0x0e00_0000, 0x401f_63ff), // TBL
                        32 => (0x0f00_a400, 0x603f_03ff), // USHLL / SSHLL (2) / UXTL / SXTL
                        31 => (0x7ea0_d400, 0x005f_03ff), // FABD (scalar)
                        30 => (0x0e00_0c00, 0x401f_03ff), // DUP (general)
                        29 => (0x0ea1_d800, 0x6000_03ff), // FRECPE / FRSQRTE (vector, single)
                        28 => (0x0e20_1c00, 0x60df_03ff), // AND / BIC / ORR / ORN / EOR / BSL / BIT / BIF
                        27 => (0x0f00_0400, 0x607f_53ff), // SHL / USHR / SSHR / USRA / SSRA (vector)
                        26 => (0x2ea1_b800, 0x4000_03ff), // FCVTZU (vector, single)
                        24 => (0x0e21_d800, 0x4000_03ff), // SCVTF (vector, single)
                        25 => (0x0ea1_b800, 0x4000_03ff), // FCVTZS (vector, single)
                        23 => (0x1e00_0000, 0x805b_ffff), // FCVTZS / SCVTF ... with fractional bits
                        21 => (0x0e21_2800, 0x40c0_03ff), // XTN / XTN2
                        22 => (0x0e20_a400, 0x60df_0bff), // SMAXP / SMINP / UMAXP / UMINP
                        15 => (0x0e31_b800, 0x40c0_03ff), // ADDV
                        16 => (0x0e20_b800, 0x60c0_03ff), // ABS / NEG (vector)
                        17 => (0x0e20_4400, 0x60df_03ff), // SSHL / USHL
                        18 => (0x0ea0_c800, 0x6040_33ff), // FCMxx against zero
                        19 => (0x5e21_d800, 0x2040_03ff), // SCVTF / UCVTF (scalar, SIMD register)
                        20 => (0x4e00_1c00, 0x001f_03ff), // INS (general register)
                        11 => (0x0ea0_f800, 0x6040_03ff), // FABS / FNEG (vector)
                        12 => (0x0e20_9400, 0x60df_03ff), // MLA / MLS
                        13 => (0x5e00_0400, 0x001f_03ff), // DUP (element) to scalar
                        14 => (0x5f80_9000, 0x007f_0bff), // FMUL (scalar, by element)
                        7 => (0x0e00_0800, 0x40df_73ff), // ZIP / UZP / TRN
                        8 => (0x0e20_0800, 0x40c0_03ff), // REV64
                        9 => (0x0e00_0400, 0x401f_03ff), // DUP (element)
                        10 => (0x6e00_0400, 0x001f_7bff), // INS (element)
                        0 | 1 => (0x1e00_0000u32, 0x807f_ffffu32), // scalar FP
                        2 => (0x1f00_0000, 0x007f_ffff),           // FMADD family
                        3 => (0x0f80_0000, 0x407f_ffff),           // FP by element
                        // FP vector arithmetic (three same, opcode 11xxx)
                        4 => (0x0e20_c400, 0x60df_3bff),
                        _ => (0x0e00_0000, 0x60ff_ffff), // SIMD copy / logic / immediate / three same / ext
                    };
                    let w = fixed | (rnd() as u32 & free);
                    let insn = decode(w);
                    let fp = !matches!(insn, Insn::Undefined(_)) && {
                        let mut any = false;
                        each_vreg(&insn, &mut |_, _| any = true);
                        any
                    };
                    let mut keeps = true;
                    each_reg(&insn, &mut |r, _| {
                        if matches!(r, Reg::X(27) | Reg::X(28) | Reg::Sp) {
                            keeps = false;
                        }
                    });
                    if fp && keeps {
                        code.push(w);
                    }
                }
                // Sometimes an FP load or store around x28.
                if rnd() % 5 == 0 {
                    let rt = (rnd() % 32) as u32;
                    let rt2 = (rnd() % 32) as u32;
                    let (size, opc_hi) = match rnd() % 5 {
                        4 => (0u32, 1u32), // 128-bit
                        s => (s as u32, 0),
                    };
                    let opc = opc_hi << 1 | (rnd() % 2) as u32;
                    let w = match rnd() % 4 {
                        0 => size << 30 | 0x3d00_0000 | opc << 22 | ((rnd() % 64) as u32) << 10 | 28 << 5 | rt,
                        1 => {
                            let mode = [0u32, 1, 3][(rnd() % 3) as usize];
                            let imm9 = ((rnd() % 512) as u32).wrapping_sub(256) & 0x1ff;
                            size << 30 | 0x3c00_0000 | opc << 22 | imm9 << 12 | mode << 10 | 28 << 5 | rt
                        }
                        2 => {
                            let option = [2u32, 3, 6, 7][(rnd() % 4) as usize];
                            size << 30 | 0x3c20_0800 | opc << 22 | 27 << 16 | option << 13 | ((rnd() % 2) as u32) << 12 | 28 << 5 | rt
                        }
                        _ => {
                            let popc = (rnd() % 3) as u32;
                            let mode = 1 + (rnd() % 3) as u32;
                            let imm7 = ((rnd() % 32) as u32).wrapping_sub(16) & 0x7f;
                            let rt2 = if rt2 == rt { (rt + 1) % 32 } else { rt2 };
                            popc << 30 | 0x2c00_0000 | mode << 23 | ((rnd() % 2) as u32) << 22 | imm7 << 15 | rt2 << 10 | 28 << 5 | rt
                        }
                    };
                    if !matches!(decode(w), Insn::Undefined(_)) {
                        code.push(w);
                    }
                }
                // Sometimes LDXR / STXR at x28 (aligned), matching or not.
                if rnd() % 8 == 0 {
                    let size = (rnd() % 4) as u32;
                    let rt = (rnd() % 27) as u32;
                    let rs = (rnd() % 27) as u32;
                    let ld = size << 30 | 0x085f_7c00 | 28 << 5 | rt;
                    let size2 = if rnd() % 4 == 0 { (rnd() % 4) as u32 } else { size };
                    let rt2 = (rnd() % 27) as u32;
                    let rs = if rs == rt2 { (rs + 1) % 27 } else { rs };
                    let st = size2 << 30 | 0x0800_7c00 | rs << 16 | 28 << 5 | rt2;
                    if rnd() % 5 != 0 {
                        code.push(ld);
                    }
                    code.push(st);
                }
                // Sometimes an LSE atomic (LDADD ... SWP) or CAS at x28.
                if rnd() % 8 == 0 {
                    let size = (rnd() % 4) as u32;
                    let rs = (rnd() % 27) as u32;
                    let rt = (rnd() % 32) as u32; // 31: the ST... forms
                    let rt = if rt >= 27 && rt != 31 { rt - 5 } else { rt };
                    let w = if rnd() % 4 == 0 {
                        // CAS / CASA / CASL / CASAL
                        size << 30 | 0x08a0_7c00 | ((rnd() % 2) as u32) << 22 | rs << 16 | ((rnd() % 2) as u32) << 15 | 28 << 5 | rt
                    } else {
                        let (o3, opc) = if rnd() % 9 == 0 { (1u32, 0u32) } else { (0, (rnd() % 8) as u32) };
                        size << 30 | 0x3820_0000 | ((rnd() % 4) as u32) << 22 | rs << 16 | o3 << 15 | opc << 12 | 28 << 5 | rt
                    };
                    if matches!(decode(w), Insn::Atomic { .. } | Insn::Cas { .. }) {
                        code.push(w);
                    }
                }
                // Sometimes LDXP / STXP of 32-bit pairs at x28 (one 8-byte
                // compare-and-swap; 64-bit pairs need 16-byte alignment, see
                // exclusive_pairs).
                if rnd() % 10 == 0 {
                    let rt = (rnd() % 27) as u32;
                    let rt2 = (rt + 1 + (rnd() % 26) as u32) % 27;
                    let nt = (rnd() % 27) as u32;
                    let nt2 = (rnd() % 27) as u32;
                    let mut rs = (rnd() % 27) as u32;
                    while rs == nt || rs == nt2 {
                        rs = (rs + 1) % 27;
                    }
                    if rnd() % 5 != 0 {
                        code.push(0x887f_0000 | rt2 << 10 | 28 << 5 | rt);
                    }
                    code.push(0x8820_0000 | rs << 16 | nt2 << 10 | 28 << 5 | nt);
                }
                // Sometimes LD1 / ST1 (1-4 registers) at x28, maybe post-indexed.
                if rnd() % 6 == 0 {
                    let opcode = [0b0111u32, 0b1010, 0b0110, 0b0010, 0b1000, 0b0000, 0b0100][(rnd() % 7) as usize];
                    let post = (rnd() % 2) as u32;
                    // Post-index by the size, or by x27 (a small index).
                    let rm = if post == 1 { if rnd() % 2 == 0 { 31 } else { 27 } } else { 0 };
                    let w = ((rnd() % 2) as u32) << 30
                        | 0x0c00_0000
                        | post << 23
                        | ((rnd() % 2) as u32) << 22
                        | rm << 16
                        | opcode << 12
                        | ((rnd() % 4) as u32) << 10
                        | 28 << 5
                        | (rnd() % 32) as u32;
                    if !matches!(decode(w), Insn::Undefined(_)) {
                        code.push(w);
                    }
                }
                // Sometimes LD1 / ST1 of one lane, or LD1R, at x28, maybe post-indexed.
                if rnd() % 6 == 0 {
                    let post = (rnd() % 2) as u32;
                    let rm = if post == 1 { 31 } else { 0 };
                    let opcode = [0u32, 2, 4, 6][(rnd() % 4) as usize];
                    let w = ((rnd() % 2) as u32) << 30
                        | 0x0d00_0000
                        | post << 23
                        | ((rnd() % 2) as u32) << 22
                        | rm << 16
                        | opcode << 13
                        | ((rnd() % 2) as u32) << 12
                        | ((rnd() % 4) as u32) << 10
                        | 28 << 5
                        | (rnd() % 32) as u32;
                    if !matches!(decode(w), Insn::Undefined(_)) {
                        code.push(w);
                    }
                }
                // Sometimes a load or store around x28.
                if rnd() % 3 == 0 {
                    let rt = (rnd() % 27) as u32;
                    let rt2 = (rnd() % 27) as u32;
                    let size = (rnd() % 4) as u32;
                    let opc = match size {
                        3 => (rnd() % 2) as u32,
                        2 => (rnd() % 3) as u32,
                        _ => (rnd() % 4) as u32,
                    };
                    let w = match rnd() % 4 {
                        // unsigned offset
                        0 => size << 30 | 0x3900_0000 | opc << 22 | ((rnd() % 64) as u32) << 10 | 28 << 5 | rt,
                        // unscaled / post / pre index
                        1 => {
                            let mode = [0u32, 1, 3][(rnd() % 3) as usize];
                            let imm9 = ((rnd() % 512) as u32).wrapping_sub(256) & 0x1ff;
                            size << 30 | 0x3800_0000 | opc << 22 | imm9 << 12 | mode << 10 | 28 << 5 | rt
                        }
                        // register offset, index x27
                        2 => {
                            let option = [2u32, 3, 6, 7][(rnd() % 4) as usize];
                            size << 30 | 0x3820_0800 | opc << 22 | 27 << 16 | option << 13 | ((rnd() % 2) as u32) << 12 | 28 << 5 | rt
                        }
                        // pair
                        _ => {
                            let (popc, load) = [(0u32, 0u32), (0, 1), (1, 1), (2, 0), (2, 1)][(rnd() % 5) as usize];
                            let mode = 1 + (rnd() % 3) as u32;
                            let imm7 = ((rnd() % 64) as u32).wrapping_sub(32) & 0x7f;
                            let rt2 = if rt2 == rt { (rt + 1) % 27 } else { rt2 };
                            popc << 30 | 0x2800_0000 | mode << 23 | load << 22 | imm7 << 15 | rt2 << 10 | 28 << 5 | rt
                        }
                    };
                    if !matches!(decode(w), Insn::Undefined(_)) {
                        code.push(w);
                    }
                }
                // Sometimes a forward conditional branch or cbz/tbz.
                if rnd() % 6 == 0 && code.len() + 2 < len {
                    let skip = 1 + (rnd() % 3) as u32;
                    let reg = (rnd() % 8) as u32;
                    let w = match rnd() % 3 {
                        0 => 0x5400_0000 | (skip + 1) << 5 | (rnd() % 14) as u32, // b.cond
                        1 => 0xb400_0000 | (rnd() % 2) as u32 * 0x0100_0000 | (skip + 1) << 5 | reg, // cbz/cbnz x
                        _ => 0x3600_0000 | (rnd() % 2) as u32 * 0x0100_0000 | ((rnd() % 32) as u32) << 19 | (skip + 1) << 5 | reg, // tbz/tbnz w
                    };
                    code.push(w);
                }
            }
            // Sometimes calls (BL, maybe inlined) of a small function at the
            // end: a compare, a few of the program's own non-branch
            // instructions that leave x30 alone, RET. Flags do not survive
            // calls in the translator (ABI): a compare follows each call.
            let mut callee: Vec<u32> = Vec::new();
            if rnd() % 4 == 0 {
                let cmp = |r: &mut dyn FnMut() -> u64| 0xeb00_001f | ((r() % 27) as u32) << 16 | ((r() % 27) as u32) << 5;
                callee.push(cmp(&mut rnd));
                let pool: Vec<u32> = code
                    .iter()
                    .copied()
                    .filter(|&w| {
                        let insn = decode(w);
                        let mut writes_lr = false;
                        each_reg(&insn, &mut |r, wr| writes_lr |= wr && r == Reg::X(30));
                        !writes_lr && !ends_block(&insn)
                    })
                    .collect();
                for _ in 0..(rnd() % 7) {
                    if !pool.is_empty() {
                        callee.push(pool[(rnd() % pool.len() as u64) as usize]);
                    }
                }
                callee.push(0xd65f_03c0); // ret
                for _ in 0..1 + rnd() % 2 {
                    let at = (rnd() % (code.len() as u64 + 1)) as usize;
                    code.insert(at, cmp(&mut rnd));
                    code.insert(at, 0x9400_0000); // bl, fixed up below
                }
            }
            // Pad so forward branches land inside, then read the flags out.
            code.extend([0xd503_201f; 4]); // nop
            code.push(0xd53b_4200 | 29); // mrs x29, nzcv
            code.push(SVC);
            if !callee.is_empty() {
                let start = code.len();
                code.extend(&callee);
                for i in 0..start {
                    if code[i] == 0x9400_0000 {
                        code[i] = 0x9400_0000 | ((start - i) as u32 & 0x03ff_ffff);
                    }
                }
            }
            let mut args = [0u64; 8];
            for a in args.iter_mut() {
                *a = match rnd() % 4 {
                    0 => rnd() % 16,
                    1 => rnd() | 0x8000_0000_0000_0000,
                    2 => rnd() as u32 as u64,
                    _ => rnd(),
                };
            }
            // Two identical buffers; x28 points into the middle, x27 is a small index.
            let init: Vec<u8> = (0..65536).map(|_| rnd() as u8).collect();
            let mut buf_a = init.clone();
            let mut buf_b = init.clone();
            let mut a = Cpu::default();
            a.x[..8].copy_from_slice(&args);
            for i in 8..27 {
                a.x[i] = rnd();
            }
            a.x[27] = rnd() % 64;
            a.x[28] = buf_a.as_mut_ptr() as u64 + 32768;
            // Vector registers: random bits or floating-point special values.
            const SPECIAL32: [u32; 12] = [
                0, 0x8000_0000, 0x3f80_0000, 0x7f80_0000, 0xff80_0000, 0x7fc0_0000, 0x7fc1_2345,
                0x7f81_2345, 0x0000_0001, 0x4f00_0000, 0xcf00_0001, 0x5f80_0000,
            ];
            const SPECIAL64: [u64; 10] = [
                0, 0x8000_0000_0000_0000, 0x3ff0_0000_0000_0000, 0x7ff0_0000_0000_0000,
                0x7ff8_0000_0000_0000, 0x7ff0_0000_1234_5678, 0xfff8_0000_0000_0001,
                0x41e0_0000_0000_0000, 0x43e0_0000_0000_0000, 0xc3e0_0000_0000_0001,
            ];
            for v in a.v.iter_mut() {
                let lo = match rnd() % 4 {
                    0 => SPECIAL32[(rnd() % 12) as usize] as u64 | rnd() << 32,
                    1 => SPECIAL64[(rnd() % 10) as usize],
                    2 => (rnd() % 1000) as f64 as u64 ^ ((rnd() % 3) as f32 * 1.5).to_bits() as u64,
                    _ => rnd(),
                };
                *v = [lo, rnd()];
            }
            a.nzcv = ((rnd() % 16) as u32) << 28;
            a.pc = code.as_ptr() as u64;
            a.sp = 0x7000_0000;
            let mut b = a.clone();
            b.x[28] = buf_b.as_mut_ptr() as u64 + 32768;
            let start = a.clone();
            let sa = unsafe { a.run(10_000) };
            let mut jit = Jit::with_capacity(1 << 20);
            let sb = unsafe { jit.run(&mut b) };
            assert_eq!(sa, sb, "round {round}: stop differs");
            b.flag_save = a.flag_save; // translator scratch, not guest state
            b.table = a.table;
            b.vtmp = a.vtmp;
            (b.host_sp, b.host_limit) = (a.host_sp, a.host_limit);
            assert_eq!(a.x[28] - buf_a.as_ptr() as u64, b.x[28] - buf_b.as_ptr() as u64, "round {round}: base");
            b.x[28] = a.x[28];
            // The exclusive monitor's address points into the buffer too.
            if a.excl_size != 0 || b.excl_size != 0 {
                assert_eq!(
                    a.excl_addr.wrapping_sub(buf_a.as_ptr() as u64),
                    b.excl_addr.wrapping_sub(buf_b.as_ptr() as u64),
                    "round {round}: exclusive monitor address"
                );
            }
            b.excl_addr = a.excl_addr;
            if !crate::fp::exact_nan() {
                // x86 NaN mode: NaN results keep x86's bits (only the bits of an
                // already invalid result differ), so any NaN equals any NaN.
                // Lane by lane at 32 bits also covers doubles (their high half).
                let is_nan32 = |x: u32| x & 0x7f80_0000 == 0x7f80_0000 && x & 0x007f_ffff != 0;
                let is_nan64 = |x: u64| x & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000 && x & 0x000f_ffff_ffff_ffff != 0;
                for v in 0..32 {
                    for h in 0..2 {
                        if is_nan64(a.v[v][h]) && is_nan64(b.v[v][h]) {
                            b.v[v][h] = a.v[v][h];
                        }
                        for lane in 0..2 {
                            let sh = 32 * lane;
                            let (x, y) = ((a.v[v][h] >> sh) as u32, (b.v[v][h] >> sh) as u32);
                            if x != y && is_nan32(x) && is_nan32(y) {
                                b.v[v][h] = (b.v[v][h] & !(0xffff_ffffu64 << sh)) | (x as u64) << sh;
                            }
                        }
                    }
                }
            }
            if buf_a != buf_b && !crate::fp::exact_nan() {
                // x86 NaN mode: a stored NaN may differ in its bits.
                let rd = |b: &[u8], at: usize, n: usize| (0..n).fold(0u64, |v, k| v | (b[at + k] as u64) << (8 * k));
                let nan = |v: u64, n: usize| {
                    if n == 8 {
                        v & 0x7ff0_0000_0000_0000 == 0x7ff0_0000_0000_0000 && v & 0x000f_ffff_ffff_ffff != 0
                    } else {
                        v & 0x7f80_0000 == 0x7f80_0000 && v & 0x007f_ffff != 0
                    }
                };
                let excused = |i: usize| {
                    [8usize, 4].iter().any(|&n| {
                        (i.saturating_sub(n - 1)..=i).any(|j| {
                            j + n <= buf_a.len() && nan(rd(&buf_a, j, n), n) && nan(rd(&buf_b, j, n), n)
                        })
                    })
                };
                if (0..buf_a.len()).all(|i| buf_a[i] == buf_b[i] || excused(i)) {
                    buf_b.copy_from_slice(&buf_a);
                }
            }
            if buf_a != buf_b {
                let first = (0..buf_a.len()).find(|&i| buf_a[i] != buf_b[i]).unwrap();
                let mid = buf_a.len() / 2;
                let listing: Vec<String> = code.iter().map(|&w| format!("{w:08x} {:?}", decode(w))).collect();
                panic!(
                    "round {round}: memory differs at x28{:+} : interp {:02x?} jit {:02x?}\nstart v {:x?}\n{}",
                    first as i64 - mid as i64,
                    &buf_a[first..(first + 16).min(buf_a.len())],
                    &buf_b[first..(first + 16).min(buf_b.len())],
                    start.v,
                    listing.join("\n")
                );
            }
            if format!("{a:x?}") != format!("{b:x?}") && std::env::var_os("NYAN_FUZZ_BISECT").is_some() {
                // Find the first instruction after which the two differ.
                let body = &code[..code.len() - 6];
                for k in 1..=body.len() {
                    let mut c: Vec<u32> = body[..k].to_vec();
                    c.extend([0xd503_201f; 4]);
                    c.push(0xd53b_4200 | 29);
                    c.push(SVC);
                    let (mut ba, mut bb) = (init.clone(), init.clone());
                    let mut x = start.clone();
                    x.pc = c.as_ptr() as u64;
                    x.x[28] = ba.as_mut_ptr() as u64 + 32768;
                    let mut y = x.clone();
                    y.x[28] = bb.as_mut_ptr() as u64 + 32768;
                    unsafe { x.run(10_000) };
                    let mut j = Jit::with_capacity(1 << 20);
                    unsafe { j.run(&mut y) };
                    y.excl_addr = x.excl_addr.wrapping_sub(ba.as_ptr() as u64).wrapping_add(bb.as_ptr() as u64);
                    let dv: Vec<usize> = (0..32).filter(|&i| x.v[i] != y.v[i]).collect();
                    let dx: Vec<usize> = (0..27).filter(|&i| x.x[i] != y.x[i]).collect();
                    if !dv.is_empty() || !dx.is_empty() || ba != bb {
                        eprintln!("first difference after instruction {k}: {:08x} {:?}", body[k - 1], decode(body[k - 1]));
                        for &i in &dv {
                            eprintln!("  v{i}: interp {:x?} jit {:x?}", x.v[i], y.v[i]);
                        }
                        for &i in &dx {
                            eprintln!("  x{i}: interp {:#x} jit {:#x}", x.x[i], y.x[i]);
                        }
                        break;
                    }
                }
            }
            if format!("{a:x?}") != format!("{b:x?}") {
                let diff: Vec<String> = (0..31)
                    .filter(|&i| a.x[i] != b.x[i])
                    .map(|i| format!("x{i}: interp {:#x} jit {:#x}", a.x[i], b.x[i]))
                    .chain((0..32).filter(|&i| a.v[i] != b.v[i]).map(|i| format!("v{i}: interp {:x?} jit {:x?}", a.v[i], b.v[i])))
                    .chain((a.nzcv != b.nzcv).then(|| format!("nzcv: interp {:#x} jit {:#x}", a.nzcv, b.nzcv)))
                    .chain((a.pc != b.pc).then(|| format!("pc: interp {:#x} jit {:#x}", a.pc, b.pc)))
                    .collect();
                let listing: Vec<String> = code.iter().map(|&w| format!("{w:08x} {:?}", decode(w))).collect();
                panic!(
                    "round {round}: {diff:?}\nstart x {:x?} nzcv {:#x}\nstart v {:x?}\n{}",
                    start.x,
                    start.nzcv,
                    start.v,
                    listing.join("\n")
                );
            }
            checked += 1;
        }
        assert_eq!(checked, rounds);
    }

    #[test]
    fn inline_svc_calls_its_hook() {
        fn hook(cpu: &mut Cpu, imm: u16) {
            assert_eq!(imm, 0x123);
            cpu.x[0] = cpu.x[0] * 2 + cpu.x[1];
        }
        set_inline_svc(0x123, hook);
        // add x1, x1, #1; svc #0x123; svc #0x123; svc #0
        let code = [0x9100_0421u32, 0xd400_2461, 0xd400_2461, SVC];
        let mut c = Cpu { pc: code.as_ptr() as u64, ..Cpu::default() };
        c.x[0] = 5;
        let mut jit = Jit::with_capacity(1 << 20);
        assert_eq!(unsafe { jit.run(&mut c) }, Stop::Svc(0));
        assert_eq!(c.x[0], 23); // (5 * 2 + 1) * 2 + 1
        assert_eq!(jit.stats.svc_exits, 1, "only svc #0 left translated code");
    }

    #[test]
    fn shared_cache_between_threads() {
        // x1 = sum of 1..=x0, then x0 = x1.
        let code = [0xd280_0001u32, 0x8b00_0021, 0xf100_0400, 0x54ff_ffc1, 0xaa01_03e0, SVC];
        let pc = code.as_ptr() as u64;
        let cache = Cache::new(1 << 20, 1 << 10);
        let threads: Vec<_> = (0..4u64)
            .map(|t| {
                let cache = cache.clone();
                std::thread::spawn(move || {
                    let mut jit = Jit::shared(&cache);
                    for i in 0..200u64 {
                        let n = 100 + t + i;
                        let mut c = Cpu { pc, ..Cpu::default() };
                        c.x[0] = n;
                        assert_eq!(unsafe { jit.run(&mut c) }, Stop::Svc(0));
                        assert_eq!(c.x[0], n * (n + 1) / 2);
                    }
                    jit.stats
                })
            })
            .collect();
        let translated: u64 = threads.into_iter().map(|h| h.join().unwrap().insns).sum();
        // Each region is in the cache once, however many threads ran it
        // (a thread that lost a race for one threw its translation away).
        assert!(translated >= 6);
        assert!((1..=2).contains(&cache.regions()), "{} regions", cache.regions());
    }

    #[test]
    fn dropped_region_through_a_direct_jump() {
        // bl f; svc; nop; f: movz x0, #1; ret
        let mut code = vec![0x9400_0003u32, SVC, 0xd503_201f, 0xd280_0020, 0xd65f_03c0];
        let pc = code.as_ptr() as u64;
        let f = pc + 12;
        let cache = Cache::new(1 << 20, 1 << 10);
        let (mut a, mut b) = (Jit::shared(&cache), Jit::shared(&cache));
        let run = |j: &mut Jit| {
            let mut c = Cpu { pc, ..Cpu::default() };
            assert_eq!(unsafe { j.run(&mut c) }, Stop::Svc(0));
            c.x[0]
        };
        assert_eq!(run(&mut a), 1);
        assert_eq!(run(&mut a), 1);
        assert_eq!(run(&mut b), 1);
        assert_eq!(b.stats.insns, 0, "b translated nothing: the cache had it all");
        // f changes: the bl's jump into f's old code goes through the patch site.
        unsafe { std::ptr::write_volatile(&mut code[3], 0xd280_0040) };
        a.invalidate(f, 8);
        assert_eq!(a.stats.invalidated, 1);
        assert_eq!(run(&mut b), 2);
        assert_eq!(run(&mut a), 2);
        let m = cache.maps.get(0);
        assert_eq!(cache.locate(m.entry + m.insns[0].0 as usize).map(|(_, pc)| pc), Some(pc));
    }

    #[test]
    fn sub_shifted_by_61() {
        // sub x22, x27, x23, lsl #61
        let code = [0xcb17_f776, SVC];
        let mut a = Cpu::default();
        a.x[27] = 5;
        a.x[23] = 0x1234_5678_9abc_def3;
        a.pc = code.as_ptr() as u64;
        let mut b = a.clone();
        unsafe { a.run(10) };
        let mut jit = Jit::with_capacity(1 << 20);
        unsafe { jit.run(&mut b) };
        assert_eq!(a.x[22], b.x[22]);
    }

    #[test]
    fn mixed_alu() {
        let code = [
            0x9b02_7c20, // mul x0, x1, x2
            0x9bc2_7c23, // umulh x3, x1, x2
            0x9b42_7c24, // smulh x4, x1, x2
            0x1ac2_0825, // udiv w5, w1, w2   (helper)
            0xd344_fc26, // lsr x6, x1, #4
            0x9344_fc27, // asr x7, x1, #4
            0x5ac0_1028, // clz w8, w1
            0xdac0_0c29, // rev x9, x1
            0xeb02_003f, // cmp x1, x2
            0x9a82_302a, // csel x10, x1, x2, lo
            0x9a9f_17eb, // cset x11, eq
            0x7100_043f, // cmp w1, #1
            0x5a9f_a3ec, // csetm w12, lt  (csinv w12, wzr, wzr, ge)
            0xb362_1c2d, // bfi x13, x1, #30, #8 (helper)
            0x93c2_102e, // extr x14, x1, x2, #4
            0xdac0_002f, // rbit x15, x1
            0x5ac0_0050, // rbit w16, w2
            SVC,
        ];
        both(&code, &[0, 0xdead_beef_1234_5678, 0x8000_0000_0000_0007]);
        both(&code, &[0, 7, 0]);
        both(&code, &[0, 5, 5]);
        both(&code, &[0, 0, u64::MAX]);
    }
}
