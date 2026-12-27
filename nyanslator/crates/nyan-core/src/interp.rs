//! Reference interpreter: executes decoded instructions one at a time.
//!
//! It is the yardstick for the translator, not the fast path: every
//! translated block must leave the CPU state exactly as this does.
//! Guest addresses are host addresses (ARM code and x86 code share one
//! address space, as with every native bridge), so memory is accessed
//! directly.

use crate::decode::*;
use crate::fp;

/// Architectural state of one ARM64 thread. `repr(C)`: translated code
/// addresses the fields directly.
#[derive(Clone, Debug, Default)]
// 16-byte aligned: tests and apps then lay it out alike (a legacy SSE memory
// operand on a field crashed in an app but not in the fuzzer, where the Cpu
// happened to sit 16-byte aligned).
#[repr(C, align(16))]
pub struct Cpu {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// N, Z, C, V in bits 31..28, as in the NZCV register.
    pub nzcv: u32,
    pub tpidr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    /// The last load-exclusive: address, 1 + size (log2; +4 for pairs; 0 =
    /// none open, EXCL_NONE) and the value(s) it read. A store-exclusive succeeds
    /// if memory still holds them (an atomic compare-and-swap, so it works
    /// across threads). Plain fields: translated code reads them directly.
    pub excl_addr: u64,
    pub excl_size: u64,
    pub excl_v1: u64,
    pub excl_v2: u64,
    /// Scratch for translated code: x86 flags kept across an instruction that
    /// would destroy them (not architectural state).
    pub flag_save: u64,
    /// Scratch for translated code: up to four vector values kept across a
    /// few instructions (not architectural state). 16-byte aligned (see
    /// jit.rs): legacy SSE memory operands may use it.
    pub vtmp: [u64; 8],
    /// For translated code: the host stack pointer at the frame of the
    /// running region entry, and the lowest it may go for native calls
    /// (BL as x86 call, see jit.rs). Not architectural state.
    pub host_sp: u64,
    pub host_limit: u64,
    /// Address of the last IC IVAU (code at it changed): the translator
    /// drops its translations of that cache line.
    pub ic_inval: u64,
    /// For translated code: the lookup table of the thread's translator
    /// (set by `Jit::run`; indirect branches look their target up in it).
    /// Translated code is shared between threads, the tables are not.
    pub table: u64,
    /// SIMD & FP registers v0..v31: [low 64 bits, high 64 bits].
    pub v: [[u64; 2]; 32],
}

/// Why execution stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// SVC: a system call; `pc` already points past the instruction.
    Svc(u16),
    /// An instruction we cannot execute; `pc` points at it.
    Undefined { pc: u64, word: u32 },
    /// The step budget ran out.
    Budget,
    /// Execution reached code that is not ARM code (see `Jit::foreign`);
    /// `pc` points at it.
    Foreign(u64),
}

/// `excl_size` when no load-exclusive is open.
pub const EXCL_NONE: u64 = 0;

pub const N: u32 = 1 << 31;
pub const Z: u32 = 1 << 30;
pub const C: u32 = 1 << 29;
pub const V: u32 = 1 << 28;

/// Frequency reported for CNTVCT_EL0 (it counts nanoseconds).
pub const COUNTER_HZ: u64 = 1_000_000_000;

impl Cpu {
    #[inline]
    pub fn get(&self, r: Reg) -> u64 {
        match r {
            Reg::X(n) => self.x[n as usize],
            Reg::Sp => self.sp,
            Reg::Zr => 0,
        }
    }

    #[inline]
    pub fn set(&mut self, r: Reg, v: u64) {
        match r {
            Reg::X(n) => self.x[n as usize] = v,
            Reg::Sp => self.sp = v,
            Reg::Zr => {}
        }
    }

    /// Writes a 64-bit or (zero-extended) 32-bit result.
    #[inline]
    fn set_sf(&mut self, r: Reg, sf: bool, v: u64) {
        self.set(r, if sf { v } else { v as u32 as u64 });
    }

    #[inline]
    fn get_sf(&self, r: Reg, sf: bool) -> u64 {
        let v = self.get(r);
        if sf { v } else { v as u32 as u64 }
    }
}

impl Cpu {
    #[inline]
    fn vq(&self, r: u8) -> u128 {
        let [lo, hi] = self.v[r as usize];
        (hi as u128) << 64 | lo as u128
    }

    #[inline]
    fn set_vq(&mut self, r: u8, v: u128) {
        self.v[r as usize] = [v as u64, (v >> 64) as u64];
    }

    /// Scalar result: the rest of the vector register becomes zero.
    #[inline]
    fn set_scalar(&mut self, r: u8, dbl: bool, bits: u64) {
        self.v[r as usize] = [if dbl { bits } else { bits & 0xffff_ffff }, 0];
    }

    #[inline]
    fn scalar(&self, r: u8, dbl: bool) -> u64 {
        let lo = self.v[r as usize][0];
        if dbl { lo } else { lo & 0xffff_ffff }
    }
}

#[inline]
fn elem_mask(size: u8) -> u128 {
    if size >= 4 { u128::MAX } else { (1u128 << (8 << size)) - 1 }
}

/// Reads 1 << size bytes (up to 16) at `addr`.
#[inline]
unsafe fn load_v(addr: u64, size: u8) -> u128 {
    unsafe {
        if size == 4 {
            (addr as *const u128).read_unaligned()
        } else {
            load(addr, size) as u128
        }
    }
}

#[inline]
unsafe fn store_v(addr: u64, size: u8, v: u128) {
    unsafe {
        if size == 4 {
            (addr as *mut u128).write_unaligned(v)
        } else {
            store(addr, size, v as u64)
        }
    }
}

/// Atomic memory accesses for exclusives, CAS and LSE operations.
pub mod atomics {
    use std::sync::atomic::*;

    use crate::decode::AtomicOp;

    /// Compare-and-swap of 1 << size bytes; returns the previous value.
    ///
    /// # Safety
    /// `a` must be a valid, naturally aligned address.
    pub unsafe fn cas(a: u64, size: u8, old: u64, new: u64) -> u64 {
        let o = Ordering::SeqCst;
        unsafe {
            match size {
                0 => match AtomicU8::from_ptr(a as *mut u8).compare_exchange(old as u8, new as u8, o, o) {
                    Ok(v) | Err(v) => v as u64,
                },
                1 => match AtomicU16::from_ptr(a as *mut u16).compare_exchange(old as u16, new as u16, o, o) {
                    Ok(v) | Err(v) => v as u64,
                },
                2 => match AtomicU32::from_ptr(a as *mut u32).compare_exchange(old as u32, new as u32, o, o) {
                    Ok(v) | Err(v) => v as u64,
                },
                _ => match AtomicU64::from_ptr(a as *mut u64).compare_exchange(old, new, o, o) {
                    Ok(v) | Err(v) => v,
                },
            }
        }
    }

    /// 128-bit compare-and-swap (lock cmpxchg16b); true if it stored.
    ///
    /// # Safety
    /// `a` must be a valid, 16-byte aligned address.
    pub unsafe fn cas128(a: u64, old_lo: u64, old_hi: u64, new_lo: u64, new_hi: u64) -> bool {
        let ok: u8;
        unsafe {
            std::arch::asm!(
                "xchg rbx, {nl}",
                "lock cmpxchg16b [{p}]",
                "sete {ok}",
                "mov rbx, {nl}",
                p = in(reg) a,
                nl = inout(reg) new_lo => _,
                ok = out(reg_byte) ok,
                inout("rax") old_lo => _,
                inout("rdx") old_hi => _,
                in("rcx") new_hi,
            );
        }
        ok != 0
    }

    macro_rules! rmw {
        ($at:ty, $ut:ty, $st:ty, $a:expr, $op:expr, $v:expr) => {{
            let o = Ordering::SeqCst;
            let p = <$at>::from_ptr($a as *mut $ut);
            let v = $v as $ut;
            (match $op {
                AtomicOp::Add => p.fetch_add(v, o),
                AtomicOp::Clr => p.fetch_and(!v, o),
                AtomicOp::Eor => p.fetch_xor(v, o),
                AtomicOp::Set => p.fetch_or(v, o),
                AtomicOp::Umax => p.fetch_max(v, o),
                AtomicOp::Umin => p.fetch_min(v, o),
                AtomicOp::Swp => p.swap(v, o),
                AtomicOp::Smax | AtomicOp::Smin => {
                    let mut cur = p.load(o);
                    loop {
                        let (c, n) = (cur as $st, v as $st);
                        let pick = if matches!($op, AtomicOp::Smax) { c.max(n) } else { c.min(n) };
                        match p.compare_exchange(cur, pick as $ut, o, o) {
                            Ok(prev) => break prev,
                            Err(now) => cur = now,
                        }
                    }
                }
            }) as u64
        }};
    }

    /// Atomic read-modify-write of 1 << size bytes; returns the old value.
    ///
    /// # Safety
    /// `a` must be a valid, naturally aligned address.
    pub unsafe fn rmw(a: u64, size: u8, op: AtomicOp, v: u64) -> u64 {
        unsafe {
            match size {
                0 => rmw!(AtomicU8, u8, i8, a, op, v),
                1 => rmw!(AtomicU16, u16, i16, a, op, v),
                2 => rmw!(AtomicU32, u32, i32, a, op, v),
                _ => rmw!(AtomicU64, u64, i64, a, op, v),
            }
        }
    }
}

/// Does `cond` hold for these flags?
#[inline]
pub fn cond_holds(cond: u8, nzcv: u32) -> bool {
    let (n, z, c, v) = (nzcv & N != 0, nzcv & Z != 0, nzcv & C != 0, nzcv & V != 0);
    let r = match cond >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => !z && n == v,
        _ => true,
    };
    if cond & 1 == 1 && cond != 0b1111 { !r } else { r }
}

/// x + y + carry with the A64 flags.
#[inline]
pub fn add_with_carry(sf: bool, x: u64, y: u64, carry: bool) -> (u64, u32) {
    if sf {
        let (r1, c1) = x.overflowing_add(y);
        let (r, c2) = r1.overflowing_add(carry as u64);
        let v = ((x ^ r) & (y ^ r)) >> 63 != 0;
        (r, flags(r >> 63 != 0, r == 0, c1 || c2, v))
    } else {
        let (x, y) = (x as u32, y as u32);
        let (r1, c1) = x.overflowing_add(y);
        let (r, c2) = r1.overflowing_add(carry as u32);
        let v = ((x ^ r) & (y ^ r)) >> 31 != 0;
        (r as u64, flags(r >> 31 != 0, r == 0, c1 || c2, v))
    }
}

#[inline]
fn flags(n: bool, z: bool, c: bool, v: bool) -> u32 {
    (n as u32) << 31 | (z as u32) << 30 | (c as u32) << 29 | (v as u32) << 28
}

/// Flags of a logical result (C and V cleared).
#[inline]
fn logic_flags(sf: bool, r: u64) -> u32 {
    if sf { flags(r >> 63 != 0, r == 0, false, false) } else { flags((r >> 31) & 1 != 0, r as u32 == 0, false, false) }
}

#[inline]
pub fn shift_value(v: u64, shift: Shift, amount: u32, sf: bool) -> u64 {
    if sf {
        let a = amount & 63;
        match shift {
            Shift::Lsl => v << a,
            Shift::Lsr => v >> a,
            Shift::Asr => ((v as i64) >> a) as u64,
            Shift::Ror => v.rotate_right(a),
        }
    } else {
        let v = v as u32;
        let a = amount & 31;
        (match shift {
            Shift::Lsl => v << a,
            Shift::Lsr => v >> a,
            Shift::Asr => ((v as i32) >> a) as u32,
            Shift::Ror => v.rotate_right(a),
        }) as u64
    }
}

#[inline]
fn ones(n: u32) -> u64 {
    if n >= 64 { u64::MAX } else { (1u64 << n) - 1 }
}

/// SBFM / BFM / UBFM.
pub fn bitfield(op: BfOp, sf: bool, dst: u64, src: u64, r: u32, s: u32) -> u64 {
    let size = if sf { 64 } else { 32 };
    let src = if sf { src } else { src as u32 as u64 };
    let out = if s >= r {
        let width = s - r + 1;
        let field = (src >> r) & ones(width);
        match op {
            BfOp::Ubfm => field,
            BfOp::Sbfm => sext(field, width) as u64,
            BfOp::Bfm => (dst & !ones(width)) | field,
        }
    } else {
        let width = s + 1;
        let lsb = size - r;
        let field = src & ones(width);
        match op {
            BfOp::Ubfm => field << lsb,
            BfOp::Sbfm => (sext(field, width) as u64) << lsb,
            BfOp::Bfm => (dst & !(ones(width) << lsb)) | (field << lsb),
        }
    };
    if sf { out } else { out as u32 as u64 }
}

pub fn one_src(op: OneOp, sf: bool, v: u64) -> u64 {
    if sf {
        match op {
            OneOp::Rbit => v.reverse_bits(),
            OneOp::Rev16 => ((v & 0x00ff_00ff_00ff_00ff) << 8) | ((v >> 8) & 0x00ff_00ff_00ff_00ff),
            OneOp::Rev32 => (v as u32).swap_bytes() as u64 | (((v >> 32) as u32).swap_bytes() as u64) << 32,
            OneOp::Rev64 => v.swap_bytes(),
            OneOp::Clz => v.leading_zeros() as u64,
            OneOp::Cls => {
                let same = if (v as i64) < 0 { (!v).leading_zeros() } else { v.leading_zeros() };
                (same - 1) as u64
            }
        }
    } else {
        let v = v as u32;
        (match op {
            OneOp::Rbit => v.reverse_bits(),
            OneOp::Rev16 => ((v & 0x00ff_00ff) << 8) | ((v >> 8) & 0x00ff_00ff),
            OneOp::Rev32 | OneOp::Rev64 => v.swap_bytes(),
            OneOp::Clz => v.leading_zeros(),
            OneOp::Cls => (if (v as i32) < 0 { (!v).leading_zeros() } else { v.leading_zeros() }) - 1,
        }) as u64
    }
}

/// Monotonic nanoseconds, for CNTVCT_EL0.
fn counter() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[inline]
unsafe fn load(addr: u64, size: u8) -> u64 {
    let p = addr as *const u8;
    unsafe {
        match size {
            0 => *p as u64,
            1 => (p as *const u16).read_unaligned() as u64,
            2 => (p as *const u32).read_unaligned() as u64,
            _ => (p as *const u64).read_unaligned(),
        }
    }
}

#[inline]
unsafe fn store(addr: u64, size: u8, v: u64) {
    let p = addr as *mut u8;
    unsafe {
        match size {
            0 => *p = v as u8,
            1 => (p as *mut u16).write_unaligned(v as u16),
            2 => (p as *mut u32).write_unaligned(v as u32),
            _ => (p as *mut u64).write_unaligned(v),
        }
    }
}

/// The loaded value as the register receives it.
#[inline]
fn widen(v: u64, size: u8, op: MemOp) -> u64 {
    let bits = 8u32 << size;
    match op {
        MemOp::LoadSx64 => sext(v, bits) as u64,
        MemOp::LoadSx32 => sext(v, bits) as u64 as u32 as u64,
        _ => v,
    }
}

impl Cpu {
    /// Effective address of a load/store, and the new base value if it writes back.
    #[inline]
    fn address(&self, rn: Reg, addr: Addr) -> (u64, Option<u64>) {
        let base = self.get(rn);
        match addr {
            Addr::Offset(o) => (base.wrapping_add(o as u64), None),
            Addr::Pre(o) => {
                let a = base.wrapping_add(o as u64);
                (a, Some(a))
            }
            Addr::Post(o) => (base, Some(base.wrapping_add(o as u64))),
            Addr::Reg { rm, ext, shift } => (base.wrapping_add(ext.apply(self.get(rm)) << shift), None),
        }
    }

    /// Runs at most `budget` instructions.
    ///
    /// # Safety
    /// Executes guest code: every address it computes is dereferenced.
    pub unsafe fn run(&mut self, budget: u64) -> Stop {
        for _ in 0..budget {
            let word = unsafe { (self.pc as *const u32).read() };
            let insn = decode(word);
            if let Some(stop) = unsafe { self.exec(insn, word) } {
                return stop;
            }
        }
        Stop::Budget
    }

    /// Executes one instruction at `pc`.
    ///
    /// # Safety
    /// See [`Cpu::run`].
    pub unsafe fn exec(&mut self, insn: Insn, word: u32) -> Option<Stop> {
        let pc = self.pc;
        let mut next = pc.wrapping_add(4);
        match insn {
            Insn::AddSubImm { sf, sub, flags, rd, rn, imm } => {
                let x = self.get(rn);
                let (r, f) = if sub { add_with_carry(sf, x, !imm, true) } else { add_with_carry(sf, x, imm, false) };
                if flags {
                    self.nzcv = f;
                }
                self.set_sf(rd, sf, r);
            }
            Insn::AddSubShift { sf, sub, flags, rd, rn, rm, shift, amount } => {
                let y = shift_value(self.get(rm), shift, amount as u32, sf);
                self.add_sub(sf, sub, flags, rd, self.get(rn), y);
            }
            Insn::AddSubExt { sf, sub, flags, rd, rn, rm, ext, lsl } => {
                let y = ext.apply(self.get(rm)) << lsl;
                self.add_sub(sf, sub, flags, rd, self.get(rn), y);
            }
            Insn::AddSubCarry { sf, sub, flags, rd, rn, rm } => {
                let y = if sub { !self.get(rm) } else { self.get(rm) };
                let (r, f) = add_with_carry(sf, self.get(rn), y, self.nzcv & C != 0);
                if flags {
                    self.nzcv = f;
                }
                self.set_sf(rd, sf, r);
            }
            Insn::LogicImm { sf, op, rd, rn, imm } => {
                let r = self.logic(sf, op, self.get(rn), imm);
                self.set_sf(rd, sf, r);
            }
            Insn::LogicShift { sf, op, invert, rd, rn, rm, shift, amount } => {
                let mut y = shift_value(self.get(rm), shift, amount as u32, sf);
                if invert {
                    y = !y;
                }
                let r = self.logic(sf, op, self.get(rn), y);
                self.set_sf(rd, sf, r);
            }
            Insn::MovWide { sf, op, rd, imm16, shift } => {
                let imm = (imm16 as u64) << shift;
                let r = match op {
                    MovOp::Z => imm,
                    MovOp::N => !imm,
                    MovOp::K => (self.get(rd) & !(0xffffu64 << shift)) | imm,
                };
                self.set_sf(rd, sf, r);
            }
            Insn::Adr { rd, imm, page } => {
                let base = if page { pc & !0xfff } else { pc };
                self.set(rd, base.wrapping_add(imm as u64));
            }
            Insn::Bitfield { sf, op, rd, rn, immr, imms } => {
                let r = bitfield(op, sf, self.get(rd), self.get(rn), immr as u32, imms as u32);
                self.set(rd, r);
            }
            Insn::Extr { sf, rd, rn, rm, lsb } => {
                let (hi, lo) = (self.get(rn), self.get(rm));
                let r = if sf {
                    if lsb == 0 { lo } else { (lo >> lsb) | (hi << (64 - lsb)) }
                } else {
                    let (hi, lo) = (hi as u32, lo as u32);
                    (if lsb == 0 { lo } else { (lo >> lsb) | (hi << (32 - lsb)) }) as u64
                };
                self.set_sf(rd, sf, r);
            }
            Insn::ShiftVar { sf, op, rd, rn, rm } => {
                let r = shift_value(self.get(rn), op, self.get(rm) as u32, sf);
                self.set_sf(rd, sf, r);
            }
            Insn::Div { sf, signed, rd, rn, rm } => {
                let (a, b) = (self.get(rn), self.get(rm));
                let r = match (sf, signed) {
                    (true, false) => a.checked_div(b).unwrap_or(0),
                    (true, true) => if b == 0 { 0 } else { (a as i64).wrapping_div(b as i64) as u64 },
                    (false, false) => (a as u32).checked_div(b as u32).unwrap_or(0) as u64,
                    (false, true) => {
                        if b as u32 == 0 { 0 } else { (a as i32).wrapping_div(b as i32) as u32 as u64 }
                    }
                };
                self.set_sf(rd, sf, r);
            }
            Insn::OneSrc { sf, op, rd, rn } => {
                let r = one_src(op, sf, self.get(rn));
                self.set_sf(rd, sf, r);
            }
            Insn::MulAdd { sf, sub, rd, rn, rm, ra } => {
                let p = self.get(rn).wrapping_mul(self.get(rm));
                let a = self.get(ra);
                self.set_sf(rd, sf, if sub { a.wrapping_sub(p) } else { a.wrapping_add(p) });
            }
            Insn::MulLong { signed, sub, rd, rn, rm, ra } => {
                let p = if signed {
                    ((self.get(rn) as i32 as i64) * (self.get(rm) as i32 as i64)) as u64
                } else {
                    (self.get(rn) as u32 as u64) * (self.get(rm) as u32 as u64)
                };
                let a = self.get(ra);
                self.set(rd, if sub { a.wrapping_sub(p) } else { a.wrapping_add(p) });
            }
            Insn::MulHigh { signed, rd, rn, rm } => {
                let r = if signed {
                    ((self.get(rn) as i64 as i128 * self.get(rm) as i64 as i128) >> 64) as u64
                } else {
                    ((self.get(rn) as u128 * self.get(rm) as u128) >> 64) as u64
                };
                self.set(rd, r);
            }
            Insn::CondSel { sf, op, rd, rn, rm, cond } => {
                let r = if cond_holds(cond, self.nzcv) {
                    self.get(rn)
                } else {
                    let m = self.get(rm);
                    match op {
                        CselOp::Csel => m,
                        CselOp::Csinc => m.wrapping_add(1),
                        CselOp::Csinv => !m,
                        CselOp::Csneg => m.wrapping_neg(),
                    }
                };
                self.set_sf(rd, sf, r);
            }
            Insn::CondCmp { sf, sub, rn, rhs, nzcv, cond } => {
                if cond_holds(cond, self.nzcv) {
                    let y = match rhs {
                        CcmpRhs::Reg(r) => self.get(r),
                        CcmpRhs::Imm(i) => i as u64,
                    };
                    let x = self.get(rn);
                    let (_, f) = if sub { add_with_carry(sf, x, !y, true) } else { add_with_carry(sf, x, y, false) };
                    self.nzcv = f;
                } else {
                    self.nzcv = (nzcv as u32) << 28;
                }
            }
            Insn::B { offset, link } => {
                if link {
                    self.x[30] = next;
                }
                next = pc.wrapping_add(offset as u64);
            }
            Insn::BCond { offset, cond } => {
                if cond_holds(cond, self.nzcv) {
                    next = pc.wrapping_add(offset as u64);
                }
            }
            Insn::Cbz { sf, nonzero, rt, offset } => {
                if (self.get_sf(rt, sf) != 0) == nonzero {
                    next = pc.wrapping_add(offset as u64);
                }
            }
            Insn::Tbz { nonzero, rt, bit, offset } => {
                if ((self.get(rt) >> bit) & 1 != 0) == nonzero {
                    next = pc.wrapping_add(offset as u64);
                }
            }
            Insn::BranchReg { rn, link } => {
                let target = self.get(rn);
                if link {
                    self.x[30] = next;
                }
                next = target;
            }
            Insn::Svc { imm } => {
                self.pc = next;
                return Some(Stop::Svc(imm));
            }
            Insn::Nop | Insn::Prefetch => {}
            Insn::Mrs { rt, reg } => {
                let v = match reg {
                    SysReg::TpidrEl0 => self.tpidr,
                    SysReg::Nzcv => self.nzcv as u64,
                    SysReg::Fpcr => self.fpcr,
                    SysReg::Fpsr => self.fpsr,
                    SysReg::Cntvct => counter(),
                    SysReg::Cntfrq => COUNTER_HZ,
                    SysReg::Midr => 0x414f_d0b1, // a Cortex-A76, as the kernel would report
                    // ID_AA64PFR0_EL1: EL0 and EL1 AArch64, FP and AdvSIMD; the rest 0.
                    SysReg::Id(0b100_000) => 0x11,
                    SysReg::Id(_) => 0,
                    SysReg::Ctr => 0x8444_c004, // 64-byte I and D cache lines
                    SysReg::Dczid => 0x14,       // DC ZVA prohibited (64-byte blocks)
                };
                self.set(rt, v);
            }
            Insn::IcInvalidate { rt } => self.ic_inval = self.get(rt) & !63,
            Insn::Msr { rt, reg } => {
                let v = self.get(rt);
                match reg {
                    SysReg::TpidrEl0 => self.tpidr = v,
                    SysReg::Nzcv => self.nzcv = (v as u32) & 0xf000_0000,
                    SysReg::Fpcr => self.fpcr = v,
                    SysReg::Fpsr => self.fpsr = v,
                    _ => return Some(Stop::Undefined { pc, word }),
                }
            }
            Insn::Mem { size, op, rt, rn, addr } => {
                let (a, wb) = self.address(rn, addr);
                if op == MemOp::Store {
                    unsafe { store(a, size, self.get(rt)) };
                } else {
                    let v = widen(unsafe { load(a, size) }, size, op);
                    self.set(rt, v);
                }
                if let Some(b) = wb {
                    self.set(rn, b);
                }
            }
            Insn::LoadLiteral { size, signed, rt, offset } => {
                let a = pc.wrapping_add(offset as u64);
                let v = unsafe { load(a, size) };
                self.set(rt, if signed { sext(v, 32) as u64 } else { v });
            }
            Insn::Pair { size, op, rt, rt2, rn, addr } => {
                let (a, wb) = self.address(rn, addr);
                let step = 1u64 << size;
                if op == MemOp::Store {
                    unsafe {
                        store(a, size, self.get(rt));
                        store(a.wrapping_add(step), size, self.get(rt2));
                    }
                } else {
                    let v1 = widen(unsafe { load(a, size) }, size, op);
                    let v2 = widen(unsafe { load(a.wrapping_add(step), size) }, size, op);
                    self.set(rt, v1);
                    self.set(rt2, v2);
                }
                if let Some(b) = wb {
                    self.set(rn, b);
                }
            }
            Insn::LoadExcl { size, rt, rn, .. } => {
                let a = self.get(rn);
                let v = unsafe { load(a, size) };
                (self.excl_addr, self.excl_size, self.excl_v1) = (a, size as u64 + 1, v);
                self.set(rt, v);
            }
            Insn::StoreExcl { size, rs, rt, rn, .. } => {
                let a = self.get(rn);
                let old = self.excl_v1;
                let ok = self.excl_addr == a
                    && self.excl_size == size as u64 + 1
                    && unsafe { atomics::cas(a, size, old, self.get(rt)) == old };
                self.excl_size = EXCL_NONE;
                self.set(rs, (!ok) as u64);
            }
            Insn::LoadExclPair { size, rt, rt2, rn } => {
                let a = self.get(rn);
                let (v1, v2) = unsafe { (load(a, size), load(a + (1 << size), size)) };
                (self.excl_addr, self.excl_size, self.excl_v1, self.excl_v2) = (a, size as u64 + 5, v1, v2);
                self.set(rt, v1);
                self.set(rt2, v2);
            }
            Insn::StoreExclPair { size, rs, rt, rt2, rn } => {
                let a = self.get(rn);
                let (n1, n2) = (self.get(rt), self.get(rt2));
                let (o1, o2) = (self.excl_v1, self.excl_v2);
                let ok = self.excl_addr == a
                    && self.excl_size == size as u64 + 5
                    && unsafe {
                        if size == 3 {
                            atomics::cas128(a, o1, o2, n1, n2)
                        } else {
                            let old = (o1 & 0xffff_ffff) | o2 << 32;
                            atomics::cas(a, 3, old, (n1 & 0xffff_ffff) | n2 << 32) == old
                        }
                    };
                self.excl_size = EXCL_NONE;
                self.set(rs, (!ok) as u64);
            }
            Insn::Cas { size, rs, rt, rn } => {
                let a = self.get(rn);
                let mask = if size == 3 { u64::MAX } else { (1u64 << (8 << size)) - 1 };
                let old = unsafe { atomics::cas(a, size, self.get(rs) & mask, self.get(rt) & mask) };
                self.set(rs, old);
            }
            Insn::Atomic { size, op, rs, rt, rn } => {
                let a = self.get(rn);
                let old = unsafe { atomics::rmw(a, size, op, self.get(rs)) };
                self.set(rt, old);
            }
            Insn::Barrier => std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst),
            Insn::AcqRel { size, store: st, rt, rn } => {
                let a = self.get(rn);
                if st {
                    // STLR followed by LDAR must not be reordered (A64's
                    // release / acquire are sequentially consistent).
                    unsafe { store(a, size, self.get(rt)) };
                    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                } else {
                    let v = unsafe { load(a, size) };
                    self.set(rt, v);
                }
            }
            Insn::FpMem { size, load: l, rt, rn, addr } => {
                let (a, wb) = self.address(rn, addr);
                if l {
                    let v = unsafe { load_v(a, size) };
                    self.set_vq(rt, v);
                } else {
                    unsafe { store_v(a, size, self.vq(rt)) };
                }
                if let Some(b) = wb {
                    self.set(rn, b);
                }
            }
            Insn::FpPair { size, load: l, rt, rt2, rn, addr } => {
                let (a, wb) = self.address(rn, addr);
                let step = 1u64 << size;
                if l {
                    let (v1, v2) = unsafe { (load_v(a, size), load_v(a.wrapping_add(step), size)) };
                    self.set_vq(rt, v1);
                    self.set_vq(rt2, v2);
                } else {
                    unsafe {
                        store_v(a, size, self.vq(rt));
                        store_v(a.wrapping_add(step), size, self.vq(rt2));
                    }
                }
                if let Some(b) = wb {
                    self.set(rn, b);
                }
            }
            Insn::FpLiteral { size, rt, offset } => {
                let v = unsafe { load_v(pc.wrapping_add(offset as u64), size) };
                self.set_vq(rt, v);
            }
            Insn::Fp1 { dbl, op, rd, rn } => {
                let r = fp::fp1(op, self.scalar(rn, dbl), dbl);
                self.set_scalar(rd, dbl, r);
            }
            Insn::FpCvt { to_dbl, rd, rn } => {
                let r = fp::convert(self.scalar(rn, !to_dbl), to_dbl);
                self.set_scalar(rd, to_dbl, r);
            }
            Insn::Fp2 { dbl, op, rd, rn, rm } => {
                let r = fp::fp2(op, self.scalar(rn, dbl), self.scalar(rm, dbl), dbl);
                self.set_scalar(rd, dbl, r);
            }
            Insn::Fp3 { dbl, neg_a, neg_p, rd, rn, rm, ra } => {
                let r = fp::fma(self.scalar(ra, dbl), self.scalar(rn, dbl), self.scalar(rm, dbl), neg_a, neg_p, dbl);
                self.set_scalar(rd, dbl, r);
            }
            Insn::FpCmp { dbl, rn, rm } => {
                let b = rm.map_or(0, |m| self.scalar(m, dbl));
                self.nzcv = fp::compare(self.scalar(rn, dbl), b, dbl);
            }
            Insn::FpCcmp { dbl, rn, rm, nzcv, cond } => {
                self.nzcv = if cond_holds(cond, self.nzcv) {
                    fp::compare(self.scalar(rn, dbl), self.scalar(rm, dbl), dbl)
                } else {
                    (nzcv as u32) << 28
                };
            }
            Insn::FpCsel { dbl, rd, rn, rm, cond } => {
                let r = if cond_holds(cond, self.nzcv) { self.scalar(rn, dbl) } else { self.scalar(rm, dbl) };
                self.set_scalar(rd, dbl, r);
            }
            Insn::FpImm { dbl, rd, bits } => self.set_scalar(rd, dbl, bits),
            Insn::FpToInt { sf, dbl, unsigned, round, rd, rn } => {
                let r = fp::to_int(self.scalar(rn, dbl), dbl, sf, unsigned, round);
                self.set(rd, r);
            }
            Insn::IntToFp { sf, dbl, unsigned, rd, rn } => {
                let r = fp::from_int(self.get(rn), sf, unsigned, dbl);
                self.set_scalar(rd, dbl, r);
            }
            Insn::FmovToGp { sf, top, rd, rn } => {
                let [lo, hi] = self.v[rn as usize];
                self.set(rd, if top { hi } else if sf { lo } else { lo & 0xffff_ffff });
            }
            Insn::FmovFromGp { sf, top, rd, rn } => {
                let v = self.get(rn);
                if top {
                    self.v[rd as usize][1] = v;
                } else {
                    self.v[rd as usize] = [if sf { v } else { v & 0xffff_ffff }, 0];
                }
            }
            Insn::Movi { q, rd, imm } => self.v[rd as usize] = [imm, if q { imm } else { 0 }],
            Insn::VecLogic { q, op, rd, rn, rm } => {
                let (d, n, m) = (self.vq(rd), self.vq(rn), self.vq(rm));
                let r = match op {
                    VecLogic::And => n & m,
                    VecLogic::Bic => n & !m,
                    VecLogic::Orr => n | m,
                    VecLogic::Orn => n | !m,
                    VecLogic::Eor => n ^ m,
                    VecLogic::Bsl => (d & n) | (!d & m),
                    VecLogic::Bit => (d & !m) | (n & m),
                    VecLogic::Bif => (d & m) | (n & !m),
                };
                self.set_vq(rd, if q { r } else { r & u64::MAX as u128 });
            }
            Insn::DupGp { q, size, rd, rn } => {
                let e = self.get(rn) as u128 & elem_mask(size);
                let mut r = 0u128;
                for i in 0..(16 >> size) {
                    r |= e << (i * (8 << size));
                }
                self.set_vq(rd, if q { r } else { r & u64::MAX as u128 });
            }
            Insn::DupElem { q, size, rd, rn, index } => {
                let e = (self.vq(rn) >> (index as u32 * (8 << size))) & elem_mask(size);
                let mut r = 0u128;
                for i in 0..(16 >> size) {
                    r |= e << (i * (8 << size));
                }
                self.set_vq(rd, if q { r } else { r & u64::MAX as u128 });
            }
            Insn::InsGp { size, rd, index, rn } => {
                let shift = index as u32 * (8 << size);
                let e = self.get(rn) as u128 & elem_mask(size);
                let d = self.vq(rd) & !(elem_mask(size) << shift) | e << shift;
                self.set_vq(rd, d);
            }
            Insn::InsElem { size, rd, dst, rn, src } => {
                let e = (self.vq(rn) >> (src as u32 * (8 << size))) & elem_mask(size);
                let shift = dst as u32 * (8 << size);
                let d = self.vq(rd) & !(elem_mask(size) << shift) | e << shift;
                self.set_vq(rd, d);
            }
            Insn::MovToGp { sf, signed, size, rd, rn, index } => {
                let e = ((self.vq(rn) >> (index as u32 * (8 << size))) & elem_mask(size)) as u64;
                let v = if signed { sext(e, 8 << size) as u64 } else { e };
                self.set(rd, if sf { v } else { v & 0xffff_ffff });
            }
            Insn::Simd(w) => {
                if !crate::simd::exec(self, w) {
                    return Some(Stop::Undefined { pc, word });
                }
            }
            Insn::Undefined(_) => return Some(Stop::Undefined { pc, word }),
        }
        self.pc = next;
        None
    }

    #[inline]
    fn add_sub(&mut self, sf: bool, sub: bool, flags: bool, rd: Reg, x: u64, y: u64) {
        let (r, f) = if sub { add_with_carry(sf, x, !y, true) } else { add_with_carry(sf, x, y, false) };
        if flags {
            self.nzcv = f;
        }
        self.set_sf(rd, sf, r);
    }

    #[inline]
    fn logic(&mut self, sf: bool, op: LogicOp, x: u64, y: u64) -> u64 {
        let r = match op {
            LogicOp::And | LogicOp::Ands => x & y,
            LogicOp::Orr => x | y,
            LogicOp::Eor => x ^ y,
        };
        if op == LogicOp::Ands {
            self.nzcv = logic_flags(sf, r);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `code` (A64 words) until it executes SVC, with x0..x7 = `args`.
    fn run(code: &[u32], args: &[u64]) -> Cpu {
        let mut cpu = Cpu::default();
        cpu.x[..args.len()].copy_from_slice(args);
        let mut stack = vec![0u64; 512];
        cpu.sp = stack.as_mut_ptr() as u64 + 4096;
        cpu.pc = code.as_ptr() as u64;
        let stop = unsafe { cpu.run(100_000) };
        assert_eq!(stop, Stop::Svc(0), "{cpu:x?}");
        cpu
    }

    const SVC: u32 = 0xd400_0001;

    #[test]
    fn flags_of_add_and_sub() {
        assert_eq!(add_with_carry(true, u64::MAX, 1, false), (0, Z | C));
        assert_eq!(add_with_carry(false, 0x7fff_ffff, 1, false), (0x8000_0000, N | V));
        // 3 - 5 = -2: N set, no carry (borrow)
        assert_eq!(add_with_carry(true, 3, !5, true), ((-2i64) as u64, N));
        // 5 - 3: carry set (no borrow)
        assert_eq!(add_with_carry(true, 5, !3, true), (2, C));
    }

    #[test]
    fn bitfield_aliases() {
        // ubfx x0, x1, #4, #8 = ubfm r=4 s=11
        assert_eq!(bitfield(BfOp::Ubfm, true, 0, 0xabcd, 4, 11), 0xbc);
        // lsl w0, w1, #4 = ubfm r=28 s=27
        assert_eq!(bitfield(BfOp::Ubfm, false, 0, 0xf000_000f, 28, 27), 0xf0);
        // sxtb x0, w1 = sbfm r=0 s=7
        assert_eq!(bitfield(BfOp::Sbfm, true, 0, 0x80, 0, 7), 0xffff_ffff_ffff_ff80);
        // asr x0, x1, #63
        assert_eq!(bitfield(BfOp::Sbfm, true, 0, 1 << 63, 63, 63), u64::MAX);
        // bfi x0, x1, #8, #4 = bfm r=56 s=3
        assert_eq!(bitfield(BfOp::Bfm, true, 0xffff, 0x5, 56, 3), 0xf5ff);
    }

    #[test]
    fn loop_sums_one_to_n() {
        // mov x1, #0; loop: add x1, x1, x0; subs x0, x0, #1; b.ne loop; mov x0, x1; svc #0
        let code = [0xd280_0001, 0x8b00_0021, 0xf100_0400, 0x54ff_ffc1, 0xaa01_03e0, SVC];
        assert_eq!(run(&code, &[100]).x[0], 5050);
    }

    #[test]
    fn stack_pair_and_call() {
        // stp x29, x30, [sp, #-16]!; bl f; ldp x29, x30, [sp], #16; svc #0
        // f: lsl x0, x0, #3; ret
        let code = [0xa9bf_7bfd, 0x9400_0003, 0xa8c1_7bfd, SVC, 0xd37d_f000, 0xd65f_03c0];
        let cpu = run(&code, &[7]);
        assert_eq!(cpu.x[0], 56);
    }
}
