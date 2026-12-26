//! ARM64 (A64) instruction decoder: one 32-bit word to one [`Insn`].
//!
//! Covers the integer instruction set that compiled C, C++ and il2cpp code
//! uses; SIMD and floating point follow. Register number 31 means the stack
//! pointer or the zero register depending on the instruction; the decoder
//! resolves that into [`Reg`] so executors never need to know the rules.

/// A general-purpose register operand, with register 31 already resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reg {
    X(u8),
    Sp,
    Zr,
}

impl Reg {
    /// Register 31 is the zero register.
    pub(crate) fn zr(n: u32) -> Reg {
        if n == 31 { Reg::Zr } else { Reg::X(n as u8) }
    }
    /// Register 31 is the stack pointer.
    fn sp(n: u32) -> Reg {
        if n == 31 { Reg::Sp } else { Reg::X(n as u8) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

impl Shift {
    fn from_bits(b: u32) -> Shift {
        match b & 3 {
            0 => Shift::Lsl,
            1 => Shift::Lsr,
            2 => Shift::Asr,
            _ => Shift::Ror,
        }
    }
}

/// Register extension (UXTB ... SXTX).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extend {
    Uxtb,
    Uxth,
    Uxtw,
    Uxtx,
    Sxtb,
    Sxth,
    Sxtw,
    Sxtx,
}

impl Extend {
    fn from_bits(b: u32) -> Extend {
        match b & 7 {
            0 => Extend::Uxtb,
            1 => Extend::Uxth,
            2 => Extend::Uxtw,
            3 => Extend::Uxtx,
            4 => Extend::Sxtb,
            5 => Extend::Sxth,
            6 => Extend::Sxtw,
            _ => Extend::Sxtx,
        }
    }

    pub fn apply(self, v: u64) -> u64 {
        match self {
            Extend::Uxtb => v as u8 as u64,
            Extend::Uxth => v as u16 as u64,
            Extend::Uxtw => v as u32 as u64,
            Extend::Uxtx => v,
            Extend::Sxtb => v as i8 as i64 as u64,
            Extend::Sxth => v as i16 as i64 as u64,
            Extend::Sxtw => v as i32 as i64 as u64,
            Extend::Sxtx => v,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Orr,
    Eor,
    /// AND that sets the flags (ANDS, TST).
    Ands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MovOp {
    /// MOVN: the inverted immediate.
    N,
    /// MOVZ: the immediate, the rest zero.
    Z,
    /// MOVK: the immediate into 16 bits, the rest kept.
    K,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BfOp {
    Sbfm,
    Bfm,
    Ubfm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OneOp {
    Rbit,
    Rev16,
    /// REV32 (64-bit) or REV (32-bit): bytes reversed within each word.
    Rev32,
    Rev64,
    Clz,
    Cls,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CselOp {
    Csel,
    Csinc,
    Csinv,
    Csneg,
}

/// Second operand of a conditional compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcmpRhs {
    Reg(Reg),
    Imm(u8),
}

/// What a single load or store does with the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemOp {
    Store,
    /// Load, zero-extended.
    Load,
    /// Load, sign-extended to 64 bits.
    LoadSx64,
    /// Load, sign-extended to 32 bits (upper half zero).
    LoadSx32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomicOp {
    Add,
    Clr,
    Eor,
    Set,
    Smax,
    Smin,
    Umax,
    Umin,
    Swp,
}

/// Address of a load or store: base register `rn` plus this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addr {
    /// base + offset, base unchanged.
    Offset(i64),
    /// base += offset first, then access at the new base.
    Pre(i64),
    /// access at base, then base += offset.
    Post(i64),
    /// base + extend(rm) << shift.
    Reg { rm: Reg, ext: Extend, shift: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysReg {
    TpidrEl0,
    Nzcv,
    Fpcr,
    Fpsr,
    /// CNTVCT_EL0: virtual counter.
    Cntvct,
    /// CNTFRQ_EL0: its frequency.
    Cntfrq,
    /// MIDR_EL1, read by some apps to identify the CPU (emulated by the kernel).
    Midr,
    /// DCZID_EL0: DC ZVA block size.
    Dczid,
    /// CTR_EL0: cache line sizes.
    Ctr,
    /// An ID register (op0=3, op1=0, CRn=0): CRm << 3 | op2. Userspace reads
    /// of these are emulated by the Linux kernel.
    Id(u8),
}

/// Rounding of a float-to-integer conversion or FRINT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// To nearest, ties to even.
    Nearest,
    /// Towards +infinity.
    Up,
    /// Towards -infinity.
    Down,
    /// Towards zero.
    Zero,
    /// To nearest, ties away from zero.
    Away,
    /// The current mode (FPCR); FRINTX also signals inexact.
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fp1Op {
    Mov,
    Abs,
    Neg,
    Sqrt,
    Rint(Round),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fp2Op {
    Mul,
    Div,
    Add,
    Sub,
    Max,
    Min,
    MaxNm,
    MinNm,
    Nmul,
}

/// Bitwise operations on whole vector registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VecLogic {
    And,
    Bic,
    Orr,
    Orn,
    Eor,
    /// Bitwise select: d = (d & n) | (!d & m).
    Bsl,
    /// Insert if true: d = (d & !m) | (n & m).
    Bit,
    /// Insert if false: d = (d & m) | (n & !m).
    Bif,
}

/// One decoded A64 instruction. `sf` = 64-bit operation (else 32-bit, upper
/// half of the destination zeroed). Branch offsets are relative to the
/// instruction's own address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Insn {
    AddSubImm { sf: bool, sub: bool, flags: bool, rd: Reg, rn: Reg, imm: u64 },
    AddSubShift { sf: bool, sub: bool, flags: bool, rd: Reg, rn: Reg, rm: Reg, shift: Shift, amount: u8 },
    AddSubExt { sf: bool, sub: bool, flags: bool, rd: Reg, rn: Reg, rm: Reg, ext: Extend, lsl: u8 },
    AddSubCarry { sf: bool, sub: bool, flags: bool, rd: Reg, rn: Reg, rm: Reg },
    LogicImm { sf: bool, op: LogicOp, rd: Reg, rn: Reg, imm: u64 },
    LogicShift { sf: bool, op: LogicOp, invert: bool, rd: Reg, rn: Reg, rm: Reg, shift: Shift, amount: u8 },
    MovWide { sf: bool, op: MovOp, rd: Reg, imm16: u16, shift: u8 },
    /// ADR (`page` false: pc + imm) or ADRP (page of pc + imm).
    Adr { rd: Reg, imm: i64, page: bool },
    Bitfield { sf: bool, op: BfOp, rd: Reg, rn: Reg, immr: u8, imms: u8 },
    Extr { sf: bool, rd: Reg, rn: Reg, rm: Reg, lsb: u8 },
    ShiftVar { sf: bool, op: Shift, rd: Reg, rn: Reg, rm: Reg },
    Div { sf: bool, signed: bool, rd: Reg, rn: Reg, rm: Reg },
    OneSrc { sf: bool, op: OneOp, rd: Reg, rn: Reg },
    /// MADD / MSUB: ra ± rn * rm.
    MulAdd { sf: bool, sub: bool, rd: Reg, rn: Reg, rm: Reg, ra: Reg },
    /// SMADDL / SMSUBL / UMADDL / UMSUBL: ra ± 32x32 -> 64.
    MulLong { signed: bool, sub: bool, rd: Reg, rn: Reg, rm: Reg, ra: Reg },
    /// SMULH / UMULH: upper 64 bits of the 128-bit product.
    MulHigh { signed: bool, rd: Reg, rn: Reg, rm: Reg },
    CondSel { sf: bool, op: CselOp, rd: Reg, rn: Reg, rm: Reg, cond: u8 },
    /// CCMP (`sub`) / CCMN.
    CondCmp { sf: bool, sub: bool, rn: Reg, rhs: CcmpRhs, nzcv: u8, cond: u8 },

    B { offset: i64, link: bool },
    BCond { offset: i64, cond: u8 },
    Cbz { sf: bool, nonzero: bool, rt: Reg, offset: i64 },
    Tbz { nonzero: bool, rt: Reg, bit: u8, offset: i64 },
    /// BR / BLR (`link`) / RET.
    BranchReg { rn: Reg, link: bool },
    Svc { imm: u16 },
    Nop,
    Mrs { rt: Reg, reg: SysReg },
    Msr { rt: Reg, reg: SysReg },

    /// Single load or store of 1 << size bytes.
    Mem { size: u8, op: MemOp, rt: Reg, rn: Reg, addr: Addr },
    /// LDR (literal): load from pc + offset.
    LoadLiteral { size: u8, signed: bool, rt: Reg, offset: i64 },
    /// LDP / STP / LDPSW of two registers of 1 << size bytes.
    Pair { size: u8, op: MemOp, rt: Reg, rt2: Reg, rn: Reg, addr: Addr },
    /// LDXR / LDAXR (`acquire`).
    LoadExcl { size: u8, rt: Reg, rn: Reg, acquire: bool },
    /// STXR / STLXR: status (0 = stored) into `rs`.
    StoreExcl { size: u8, rs: Reg, rt: Reg, rn: Reg, release: bool },
    /// LDAR / STLR (`store`).
    AcqRel { size: u8, store: bool, rt: Reg, rn: Reg },
    /// LDXP / LDAXP: two registers of 1 << size bytes.
    LoadExclPair { size: u8, rt: Reg, rt2: Reg, rn: Reg },
    /// STXP / STLXP: status into `rs`.
    StoreExclPair { size: u8, rs: Reg, rt: Reg, rt2: Reg, rn: Reg },
    /// CAS family: compare with rs, store rt; rs gets the old value.
    Cas { size: u8, rs: Reg, rt: Reg, rn: Reg },
    /// LSE atomic memory operations (LDADD ... SWP): rt gets the old value.
    Atomic { size: u8, op: AtomicOp, rs: Reg, rt: Reg, rn: Reg },
    /// PRFM and similar: no effect here.
    Prefetch,
    // ----- SIMD & floating point. `dbl`: double precision (else single).
    // Vector registers are plain numbers 0..31. -----
    /// Load/store of a SIMD&FP register of 1 << size bytes (size 4 = 128 bits).
    FpMem { size: u8, load: bool, rt: u8, rn: Reg, addr: Addr },
    FpPair { size: u8, load: bool, rt: u8, rt2: u8, rn: Reg, addr: Addr },
    FpLiteral { size: u8, rt: u8, offset: i64 },
    Fp1 { dbl: bool, op: Fp1Op, rd: u8, rn: u8 },
    /// FCVT between single and double.
    FpCvt { to_dbl: bool, rd: u8, rn: u8 },
    Fp2 { dbl: bool, op: Fp2Op, rd: u8, rn: u8, rm: u8 },
    /// FMADD / FMSUB / FNMADD / FNMSUB: (neg_a ? -a : a) + (neg_p ? -(n*m) : n*m), fused.
    Fp3 { dbl: bool, neg_a: bool, neg_p: bool, rd: u8, rn: u8, rm: u8, ra: u8 },
    /// FCMP / FCMPE; `rm` None compares with zero.
    FpCmp { dbl: bool, rn: u8, rm: Option<u8> },
    FpCcmp { dbl: bool, rn: u8, rm: u8, nzcv: u8, cond: u8 },
    FpCsel { dbl: bool, rd: u8, rn: u8, rm: u8, cond: u8 },
    /// FMOV (scalar immediate): the value's bits.
    FpImm { dbl: bool, rd: u8, bits: u64 },
    /// FCVT[NPMZA][SU]: float to integer register.
    FpToInt { sf: bool, dbl: bool, unsigned: bool, round: Round, rd: Reg, rn: u8 },
    /// SCVTF / UCVTF: integer register to float.
    IntToFp { sf: bool, dbl: bool, unsigned: bool, rd: u8, rn: Reg },
    /// FMOV general <- vector: W from S, X from D, or X from V.D[1] (`top`).
    FmovToGp { sf: bool, top: bool, rd: Reg, rn: u8 },
    /// FMOV vector <- general (`top`: into V.D[1], keeping the rest).
    FmovFromGp { sf: bool, top: bool, rd: u8, rn: Reg },
    /// MOVI / MVNI / FMOV (vector immediate): every 64-bit half = `imm`, upper
    /// half zero unless `q`.
    Movi { q: bool, rd: u8, imm: u64 },
    VecLogic { q: bool, op: VecLogic, rd: u8, rn: u8, rm: u8 },
    /// DUP (general): every element of 1 << size bytes = rn.
    DupGp { q: bool, size: u8, rd: u8, rn: Reg },
    /// DUP (element).
    DupElem { q: bool, size: u8, rd: u8, rn: u8, index: u8 },
    /// INS (general): element `index` of rd = rn.
    InsGp { size: u8, rd: u8, index: u8, rn: Reg },
    /// INS (element).
    InsElem { size: u8, rd: u8, dst: u8, rn: u8, src: u8 },
    /// UMOV / SMOV: element to general register.
    MovToGp { sf: bool, signed: bool, size: u8, rd: Reg, rn: u8, index: u8 },
    /// An Advanced SIMD instruction run by [`crate::simd`] (raw word).
    Simd(u32),
    /// DMB / DSB (full): a store-load fence.
    Barrier,
    /// IC IVAU: the code at the address in rt changed.
    IcInvalidate { rt: Reg },
    /// Not (yet) supported.
    Undefined(u32),
}

#[inline]
fn bits(w: u32, hi: u32, lo: u32) -> u32 {
    (w >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

#[inline]
fn bit(w: u32, n: u32) -> bool {
    (w >> n) & 1 != 0
}

/// Sign-extends the low `n` bits of `v`.
#[inline]
pub fn sext(v: u64, n: u32) -> i64 {
    let s = 64 - n;
    ((v << s) as i64) >> s
}

/// The logical-immediate value of (N, imms, immr), or None if reserved.
pub fn decode_bit_masks(n: bool, imms: u32, immr: u32, sf: bool) -> Option<u64> {
    let combined = ((n as u32) << 6) | (!imms & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros();
    if len < 1 || (!sf && len > 5) {
        return None;
    }
    let size = 1u32 << len;
    let levels = size - 1;
    let s = imms & levels;
    let r = immr & levels;
    if s == levels {
        return None;
    }
    let welem: u64 = (1u64 << (s + 1)) - 1;
    let mask = if size == 64 { u64::MAX } else { (1u64 << size) - 1 };
    let elem = if r == 0 { welem } else { ((welem >> r) | (welem << (size - r))) & mask };
    let mut out = 0u64;
    let mut i = 0;
    while i < 64 {
        out |= elem << i;
        i += size;
    }
    Some(if sf { out } else { out & 0xffff_ffff })
}

pub fn decode(w: u32) -> Insn {
    match decode_base(w) {
        Insn::Undefined(_) if crate::simd::classify(w).is_some() => Insn::Simd(w),
        insn => insn,
    }
}

fn decode_base(w: u32) -> Insn {
    let op0 = bits(w, 28, 25);
    match op0 {
        0b1000 | 0b1001 => data_imm(w),
        0b1010 | 0b1011 => branch_sys(w),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => load_store(w),
        0b0101 | 0b1101 => data_reg(w),
        0b0111 | 0b1111 => simd_fp(w),
        _ => Insn::Undefined(w),
    }
}

fn data_imm(w: u32) -> Insn {
    let sf = bit(w, 31);
    let rd = bits(w, 4, 0);
    let rn = bits(w, 9, 5);
    match bits(w, 25, 23) {
        0b000 | 0b001 => {
            let imm = ((bits(w, 23, 5) << 2) | bits(w, 30, 29)) as u64;
            let page = bit(w, 31);
            let imm = if page { sext(imm, 21) << 12 } else { sext(imm, 21) };
            Insn::Adr { rd: Reg::zr(rd), imm, page }
        }
        0b010 => {
            let flags = bit(w, 29);
            let mut imm = bits(w, 21, 10) as u64;
            if bit(w, 22) {
                imm <<= 12;
            }
            Insn::AddSubImm {
                sf,
                sub: bit(w, 30),
                flags,
                rd: if flags { Reg::zr(rd) } else { Reg::sp(rd) },
                rn: Reg::sp(rn),
                imm,
            }
        }
        0b100 => {
            let n = bit(w, 22);
            if !sf && n {
                return Insn::Undefined(w);
            }
            let Some(imm) = decode_bit_masks(n, bits(w, 15, 10), bits(w, 21, 16), sf) else {
                return Insn::Undefined(w);
            };
            let op = match bits(w, 30, 29) {
                0 => LogicOp::And,
                1 => LogicOp::Orr,
                2 => LogicOp::Eor,
                _ => LogicOp::Ands,
            };
            let rd = if op == LogicOp::Ands { Reg::zr(rd) } else { Reg::sp(rd) };
            Insn::LogicImm { sf, op, rd, rn: Reg::zr(rn), imm }
        }
        0b101 => {
            let hw = bits(w, 22, 21);
            if !sf && hw > 1 {
                return Insn::Undefined(w);
            }
            let op = match bits(w, 30, 29) {
                0 => MovOp::N,
                2 => MovOp::Z,
                3 => MovOp::K,
                _ => return Insn::Undefined(w),
            };
            Insn::MovWide { sf, op, rd: Reg::zr(rd), imm16: bits(w, 20, 5) as u16, shift: (hw * 16) as u8 }
        }
        0b110 => {
            let n = bit(w, 22);
            if n != sf {
                return Insn::Undefined(w);
            }
            let op = match bits(w, 30, 29) {
                0 => BfOp::Sbfm,
                1 => BfOp::Bfm,
                2 => BfOp::Ubfm,
                _ => return Insn::Undefined(w),
            };
            let (immr, imms) = (bits(w, 21, 16), bits(w, 15, 10));
            if !sf && (immr > 31 || imms > 31) {
                return Insn::Undefined(w);
            }
            Insn::Bitfield { sf, op, rd: Reg::zr(rd), rn: Reg::zr(rn), immr: immr as u8, imms: imms as u8 }
        }
        0b111 => {
            if bits(w, 30, 29) != 0 || bit(w, 21) || bit(w, 22) != sf {
                return Insn::Undefined(w);
            }
            let lsb = bits(w, 15, 10);
            if !sf && lsb > 31 {
                return Insn::Undefined(w);
            }
            Insn::Extr { sf, rd: Reg::zr(rd), rn: Reg::zr(rn), rm: Reg::zr(bits(w, 20, 16)), lsb: lsb as u8 }
        }
        _ => Insn::Undefined(w),
    }
}

fn branch_sys(w: u32) -> Insn {
    // B / BL
    if bits(w, 30, 26) == 0b00101 {
        return Insn::B { offset: sext(bits(w, 25, 0) as u64, 26) << 2, link: bit(w, 31) };
    }
    // CBZ / CBNZ
    if bits(w, 30, 25) == 0b011010 {
        return Insn::Cbz {
            sf: bit(w, 31),
            nonzero: bit(w, 24),
            rt: Reg::zr(bits(w, 4, 0)),
            offset: sext(bits(w, 23, 5) as u64, 19) << 2,
        };
    }
    // TBZ / TBNZ
    if bits(w, 30, 25) == 0b011011 {
        return Insn::Tbz {
            nonzero: bit(w, 24),
            rt: Reg::zr(bits(w, 4, 0)),
            bit: ((bits(w, 31, 31) << 5) | bits(w, 23, 19)) as u8,
            offset: sext(bits(w, 18, 5) as u64, 14) << 2,
        };
    }
    // B.cond
    if bits(w, 31, 24) == 0b0101_0100 && !bit(w, 4) {
        return Insn::BCond { offset: sext(bits(w, 23, 5) as u64, 19) << 2, cond: bits(w, 3, 0) as u8 };
    }
    // SVC
    if w & 0xffe0_001f == 0xd400_0001 {
        return Insn::Svc { imm: bits(w, 20, 5) as u16 };
    }
    // BR / BLR / RET (also the pointer-authenticated forms without the key check)
    if bits(w, 31, 25) == 0b110_1011 && bits(w, 20, 16) == 0b11111 {
        let opc = bits(w, 24, 21);
        let op3 = bits(w, 15, 10);
        let rn = Reg::zr(bits(w, 9, 5));
        match (opc, op3) {
            (0b0000, 0) => return Insn::BranchReg { rn, link: false },
            (0b0001, 0) => return Insn::BranchReg { rn, link: true },
            (0b0010, 0) => return Insn::BranchReg { rn, link: false },
            // RETAA / RETAB: return through x30.
            (0b0010, 0b000010) | (0b0010, 0b000011) if bits(w, 9, 0) == 0x3ff => {
                return Insn::BranchReg { rn: Reg::X(30), link: false };
            }
            _ => return Insn::Undefined(w),
        }
    }
    // DMB / DSB over loads and stores: x86 keeps every order but a later
    // load passing an earlier store, which these forbid (DMB ISHLD and
    // ISHST need nothing on x86).
    if w & 0xffff_f01f == 0xd503_301f && matches!(bits(w, 7, 5), 4 | 5) && bits(w, 11, 8) & 3 == 3 {
        return Insn::Barrier;
    }
    // System: hints (NOP, BTI, PACIASP, ...), other barriers, CLREX.
    if w & 0xffff_f01f == 0xd503_201f || w & 0xffff_f01f == 0xd503_301f {
        return Insn::Nop;
    }
    // SYS with op1=3, CRn=7: DC CVAC/CVAU/CVAP/CVADP/CIVAC (cache cleaning,
    // nothing to do on x86) and IC IVAU (code changed: translations of it
    // must go). DC ZVA stays undefined, DCZID_EL0 reports it prohibited.
    if bits(w, 31, 19) == 0b1101_0101_0000_1 && bits(w, 18, 16) == 0b011 && bits(w, 15, 12) == 7 && bits(w, 7, 5) == 1 {
        if bits(w, 11, 8) == 5 {
            return Insn::IcInvalidate { rt: Reg::zr(bits(w, 4, 0)) };
        }
        if matches!(bits(w, 11, 8), 10 | 11 | 12 | 13 | 14) {
            return Insn::Nop;
        }
    }
    // MRS / MSR (register)
    if bits(w, 31, 22) == 0b11_0101_0100 && bit(w, 20) {
        let read = bit(w, 21);
        let sysreg = bits(w, 19, 5);
        let reg = match sysreg {
            0b1_011_1101_0000_010 => SysReg::TpidrEl0,
            0b1_011_0100_0010_000 => SysReg::Nzcv,
            0b1_011_0100_0100_000 => SysReg::Fpcr,
            0b1_011_0100_0100_001 => SysReg::Fpsr,
            0b1_011_1110_0000_010 => SysReg::Cntvct,
            0b1_011_1110_0000_000 => SysReg::Cntfrq,
            0b1_000_0000_0000_000 => SysReg::Midr,
            r if r >> 7 == 0b1_000_0000 => SysReg::Id((r & 0x7f) as u8),
            0b1_011_0000_0000_111 => SysReg::Dczid,
            0b1_011_0000_0000_001 => SysReg::Ctr,
            _ => return Insn::Undefined(w),
        };
        let rt = Reg::zr(bits(w, 4, 0));
        return if read { Insn::Mrs { rt, reg } } else { Insn::Msr { rt, reg } };
    }
    Insn::Undefined(w)
}

fn load_store(w: u32) -> Insn {
    let rt = bits(w, 4, 0);
    let rn = Reg::sp(bits(w, 9, 5));
    if bit(w, 26) {
        return fp_load_store(w);
    }
    // Load/store exclusive and ordered.
    if bits(w, 29, 24) == 0b00_1000 {
        let size = bits(w, 31, 30) as u8;
        let o2 = bit(w, 23);
        let l = bit(w, 22);
        let o1 = bit(w, 21);
        let o0 = bit(w, 15);
        let rs = bits(w, 20, 16);
        if o1 {
            if o2 {
                // CAS, CASA, CASL, CASAL (Rt2 field all ones)
                if bits(w, 14, 10) != 0b11111 {
                    return Insn::Undefined(w);
                }
                return Insn::Cas { size, rs: Reg::zr(rs), rt: Reg::zr(rt), rn };
            }
            if size < 2 {
                return Insn::Undefined(w); // CASP: later
            }
            let rt2 = Reg::zr(bits(w, 14, 10));
            return if l {
                Insn::LoadExclPair { size, rt: Reg::zr(rt), rt2, rn }
            } else {
                Insn::StoreExclPair { size, rs: Reg::zr(rs), rt: Reg::zr(rt), rt2, rn }
            };
        }
        return match (o2, l) {
            (false, true) => Insn::LoadExcl { size, rt: Reg::zr(rt), rn, acquire: o0 },
            (false, false) => Insn::StoreExcl { size, rs: Reg::zr(rs), rt: Reg::zr(rt), rn, release: o0 },
            (true, true) => Insn::AcqRel { size, store: false, rt: Reg::zr(rt), rn },
            (true, false) => Insn::AcqRel { size, store: true, rt: Reg::zr(rt), rn },
        };
    }
    // Load register (literal).
    if bits(w, 29, 27) == 0b011 && bits(w, 25, 24) == 0 {
        let offset = sext(bits(w, 23, 5) as u64, 19) << 2;
        return match bits(w, 31, 30) {
            0 => Insn::LoadLiteral { size: 2, signed: false, rt: Reg::zr(rt), offset },
            1 => Insn::LoadLiteral { size: 3, signed: false, rt: Reg::zr(rt), offset },
            2 => Insn::LoadLiteral { size: 2, signed: true, rt: Reg::zr(rt), offset },
            _ => Insn::Prefetch,
        };
    }
    // Load/store pair.
    if bits(w, 29, 27) == 0b101 {
        let opc = bits(w, 31, 30);
        let load = bit(w, 22);
        let (size, op) = match (opc, load) {
            (0, false) => (2, MemOp::Store),
            (0, true) => (2, MemOp::Load),
            (1, true) => (2, MemOp::LoadSx64),
            (2, false) => (3, MemOp::Store),
            (2, true) => (3, MemOp::Load),
            _ => return Insn::Undefined(w),
        };
        let off = sext(bits(w, 21, 15) as u64, 7) << size;
        let addr = match bits(w, 24, 23) {
            0b00 | 0b10 => Addr::Offset(off),
            0b01 => Addr::Post(off),
            _ => Addr::Pre(off),
        };
        return Insn::Pair { size, op, rt: Reg::zr(rt), rt2: Reg::zr(bits(w, 14, 10)), rn, addr };
    }
    // Load/store register: unsigned offset, imm9 forms, register offset.
    if bits(w, 29, 27) == 0b111 {
        let size = bits(w, 31, 30) as u8;
        let opc = bits(w, 23, 22);
        // Atomic memory operations (LSE).
        if bits(w, 11, 10) == 0 && !bit(w, 24) && bit(w, 21) {
            let o3 = bit(w, 15);
            let op = match (o3, bits(w, 14, 12)) {
                (false, 0) => AtomicOp::Add,
                (false, 1) => AtomicOp::Clr,
                (false, 2) => AtomicOp::Eor,
                (false, 3) => AtomicOp::Set,
                (false, 4) => AtomicOp::Smax,
                (false, 5) => AtomicOp::Smin,
                (false, 6) => AtomicOp::Umax,
                (false, 7) => AtomicOp::Umin,
                (true, 0) => AtomicOp::Swp,
                _ => return Insn::Undefined(w),
            };
            return Insn::Atomic { size, op, rs: Reg::zr(bits(w, 20, 16)), rt: Reg::zr(rt), rn };
        }
        let op = match (size, opc) {
            (_, 0) => MemOp::Store,
            (_, 1) => MemOp::Load,
            (3, 2) => return Insn::Prefetch,
            (0 | 1 | 2, 2) => MemOp::LoadSx64,
            (0 | 1, 3) => MemOp::LoadSx32,
            _ => return Insn::Undefined(w),
        };
        let rt = Reg::zr(rt);
        if bit(w, 24) {
            let off = (bits(w, 21, 10) as i64) << size;
            return Insn::Mem { size, op, rt, rn, addr: Addr::Offset(off) };
        }
        if !bit(w, 21) {
            let imm = sext(bits(w, 20, 12) as u64, 9);
            let addr = match bits(w, 11, 10) {
                0b00 | 0b10 => Addr::Offset(imm), // LDUR, LDTR
                0b01 => Addr::Post(imm),
                _ => Addr::Pre(imm),
            };
            return Insn::Mem { size, op, rt, rn, addr };
        }
        if bits(w, 11, 10) == 0b10 {
            let option = bits(w, 15, 13);
            if option & 2 == 0 {
                return Insn::Undefined(w);
            }
            let shift = if bit(w, 12) { size } else { 0 };
            let addr = Addr::Reg { rm: Reg::zr(bits(w, 20, 16)), ext: Extend::from_bits(option), shift };
            return Insn::Mem { size, op, rt, rn, addr };
        }
        return Insn::Undefined(w);
    }
    Insn::Undefined(w)
}

fn data_reg(w: u32) -> Insn {
    let sf = bit(w, 31);
    let rd = bits(w, 4, 0);
    let rn = bits(w, 9, 5);
    let rm = bits(w, 20, 16);
    if !bit(w, 28) {
        if !bit(w, 24) {
            // Logical (shifted register).
            let amount = bits(w, 15, 10);
            if !sf && amount > 31 {
                return Insn::Undefined(w);
            }
            let op = match bits(w, 30, 29) {
                0 => LogicOp::And,
                1 => LogicOp::Orr,
                2 => LogicOp::Eor,
                _ => LogicOp::Ands,
            };
            return Insn::LogicShift {
                sf,
                op,
                invert: bit(w, 21),
                rd: Reg::zr(rd),
                rn: Reg::zr(rn),
                rm: Reg::zr(rm),
                shift: Shift::from_bits(bits(w, 23, 22)),
                amount: amount as u8,
            };
        }
        let sub = bit(w, 30);
        let flags = bit(w, 29);
        if !bit(w, 21) {
            let shift = Shift::from_bits(bits(w, 23, 22));
            let amount = bits(w, 15, 10);
            if shift == Shift::Ror || (!sf && amount > 31) {
                return Insn::Undefined(w);
            }
            return Insn::AddSubShift {
                sf,
                sub,
                flags,
                rd: Reg::zr(rd),
                rn: Reg::zr(rn),
                rm: Reg::zr(rm),
                shift,
                amount: amount as u8,
            };
        }
        let lsl = bits(w, 12, 10);
        if bits(w, 23, 22) != 0 || lsl > 4 {
            return Insn::Undefined(w);
        }
        return Insn::AddSubExt {
            sf,
            sub,
            flags,
            rd: if flags { Reg::zr(rd) } else { Reg::sp(rd) },
            rn: Reg::sp(rn),
            rm: Reg::zr(rm),
            ext: Extend::from_bits(bits(w, 15, 13)),
            lsl: lsl as u8,
        };
    }
    match bits(w, 24, 21) {
        0b0000 if bits(w, 15, 10) == 0 => Insn::AddSubCarry {
            sf,
            sub: bit(w, 30),
            flags: bit(w, 29),
            rd: Reg::zr(rd),
            rn: Reg::zr(rn),
            rm: Reg::zr(rm),
        },
        0b0010 if bit(w, 29) && !bit(w, 10) && !bit(w, 4) => {
            let rhs = if bit(w, 11) { CcmpRhs::Imm(rm as u8) } else { CcmpRhs::Reg(Reg::zr(rm)) };
            Insn::CondCmp {
                sf,
                sub: bit(w, 30),
                rn: Reg::zr(rn),
                rhs,
                nzcv: bits(w, 3, 0) as u8,
                cond: bits(w, 15, 12) as u8,
            }
        }
        0b0100 if !bit(w, 29) => {
            let op = match (bit(w, 30), bits(w, 11, 10)) {
                (false, 0) => CselOp::Csel,
                (false, 1) => CselOp::Csinc,
                (true, 0) => CselOp::Csinv,
                (true, 1) => CselOp::Csneg,
                _ => return Insn::Undefined(w),
            };
            Insn::CondSel {
                sf,
                op,
                rd: Reg::zr(rd),
                rn: Reg::zr(rn),
                rm: Reg::zr(rm),
                cond: bits(w, 15, 12) as u8,
            }
        }
        0b0110 if !bit(w, 29) => {
            let (rd, rn, rm) = (Reg::zr(rd), Reg::zr(rn), Reg::zr(rm));
            if !bit(w, 30) {
                match bits(w, 15, 10) {
                    0b000010 => Insn::Div { sf, signed: false, rd, rn, rm },
                    0b000011 => Insn::Div { sf, signed: true, rd, rn, rm },
                    0b001000 => Insn::ShiftVar { sf, op: Shift::Lsl, rd, rn, rm },
                    0b001001 => Insn::ShiftVar { sf, op: Shift::Lsr, rd, rn, rm },
                    0b001010 => Insn::ShiftVar { sf, op: Shift::Asr, rd, rn, rm },
                    0b001011 => Insn::ShiftVar { sf, op: Shift::Ror, rd, rn, rm },
                    _ => Insn::Undefined(w),
                }
            } else {
                if bits(w, 20, 16) != 0 {
                    return Insn::Undefined(w);
                }
                let op = match (sf, bits(w, 15, 10)) {
                    (_, 0) => OneOp::Rbit,
                    (_, 1) => OneOp::Rev16,
                    (_, 2) => OneOp::Rev32,
                    (true, 3) => OneOp::Rev64,
                    (_, 4) => OneOp::Clz,
                    (_, 5) => OneOp::Cls,
                    _ => return Insn::Undefined(w),
                };
                Insn::OneSrc { sf, op, rd, rn }
            }
        }
        op if op & 0b1000 != 0 => {
            if bits(w, 30, 29) != 0 {
                return Insn::Undefined(w);
            }
            let (rd, rn, rm, ra) = (Reg::zr(rd), Reg::zr(rn), Reg::zr(rm), Reg::zr(bits(w, 14, 10)));
            let o0 = bit(w, 15);
            match (bits(w, 23, 21), o0) {
                (0b000, sub) => Insn::MulAdd { sf, sub, rd, rn, rm, ra },
                (0b001, sub) if sf => Insn::MulLong { signed: true, sub, rd, rn, rm, ra },
                (0b101, sub) if sf => Insn::MulLong { signed: false, sub, rd, rn, rm, ra },
                (0b010, false) if sf => Insn::MulHigh { signed: true, rd, rn, rm },
                (0b110, false) if sf => Insn::MulHigh { signed: false, rd, rn, rm },
                _ => Insn::Undefined(w),
            }
        }
        _ => Insn::Undefined(w),
    }
}

/// Loads and stores of SIMD & FP registers.
fn fp_load_store(w: u32) -> Insn {
    let rt = bits(w, 4, 0) as u8;
    let rn = Reg::sp(bits(w, 9, 5));
    // Literal.
    if bits(w, 29, 27) == 0b011 && bits(w, 25, 24) == 0 {
        let size = match bits(w, 31, 30) {
            0 => 2,
            1 => 3,
            2 => 4,
            _ => return Insn::Undefined(w),
        };
        return Insn::FpLiteral { size, rt, offset: sext(bits(w, 23, 5) as u64, 19) << 2 };
    }
    // Pair.
    if bits(w, 29, 27) == 0b101 {
        let size = match bits(w, 31, 30) {
            0 => 2,
            1 => 3,
            2 => 4,
            _ => return Insn::Undefined(w),
        };
        let off = sext(bits(w, 21, 15) as u64, 7) << size;
        let addr = match bits(w, 24, 23) {
            0b00 | 0b10 => Addr::Offset(off),
            0b01 => Addr::Post(off),
            _ => Addr::Pre(off),
        };
        return Insn::FpPair { size, load: bit(w, 22), rt, rt2: bits(w, 14, 10) as u8, rn, addr };
    }
    // Single register.
    if bits(w, 29, 27) == 0b111 {
        let opc = bits(w, 23, 22);
        let size = match (bits(w, 31, 30), opc >> 1) {
            (s, 0) => s as u8,
            (0, 1) => 4,
            _ => return Insn::Undefined(w),
        };
        let load = opc & 1 == 1;
        if bit(w, 24) {
            let off = (bits(w, 21, 10) as i64) << size;
            return Insn::FpMem { size, load, rt, rn, addr: Addr::Offset(off) };
        }
        if !bit(w, 21) {
            let imm = sext(bits(w, 20, 12) as u64, 9);
            let addr = match bits(w, 11, 10) {
                0b00 => Addr::Offset(imm),
                0b01 => Addr::Post(imm),
                0b11 => Addr::Pre(imm),
                _ => return Insn::Undefined(w),
            };
            return Insn::FpMem { size, load, rt, rn, addr };
        }
        if bits(w, 11, 10) == 0b10 {
            let option = bits(w, 15, 13);
            if option & 2 == 0 {
                return Insn::Undefined(w);
            }
            let shift = if bit(w, 12) { size } else { 0 };
            let addr = Addr::Reg { rm: Reg::zr(bits(w, 20, 16)), ext: Extend::from_bits(option), shift };
            return Insn::FpMem { size, load, rt, rn, addr };
        }
    }
    Insn::Undefined(w)
}

/// The 8-bit FMOV immediate as single (`dbl` false) or double bits.
pub fn fp_imm8(imm8: u32, dbl: bool) -> u64 {
    let sign = (imm8 >> 7) as u64 & 1;
    let b6 = (imm8 >> 6) as u64 & 1;
    let low = (imm8 & 0x3f) as u64;
    if dbl {
        // sign, NOT(b6), b6 x8, imm8<5:0>, zeros
        let exp_hi = (b6 ^ 1) << 10 | (if b6 == 1 { 0xff } else { 0 }) << 2;
        sign << 63 | (exp_hi | (low >> 4)) << 52 | (low & 0xf) << 48
    } else {
        let exp_hi = (b6 ^ 1) << 7 | (if b6 == 1 { 0x1f } else { 0 }) << 2;
        sign << 31 | (exp_hi | (low >> 4)) << 23 | (low & 0xf) << 19
    }
}

/// AdvSIMDExpandImm: the 64-bit pattern of a MOVI/MVNI/FMOV (vector).
fn simd_imm(op: u32, cmode: u32, imm8: u32) -> Option<u64> {
    let imm8 = imm8 as u64;
    let rep32 = |v: u64| v | v << 32;
    let rep16 = |v: u64| v | v << 16 | v << 32 | v << 48;
    Some(match cmode >> 1 {
        0 => rep32(imm8),
        1 => rep32(imm8 << 8),
        2 => rep32(imm8 << 16),
        3 => rep32(imm8 << 24),
        4 => rep16(imm8),
        5 => rep16(imm8 << 8),
        6 => {
            if cmode & 1 == 0 {
                rep32(imm8 << 8 | 0xff)
            } else {
                rep32(imm8 << 16 | 0xffff)
            }
        }
        _ => match (cmode & 1, op) {
            (0, 0) => (0..8).fold(0, |v, i| v | imm8 << (8 * i)),
            (0, 1) => (0..8).fold(0, |v, i| v | if (imm8 >> i) & 1 == 1 { 0xff << (8 * i) } else { 0 }),
            (1, 0) => rep32(fp_imm8(imm8 as u32, false)),
            (1, 1) => fp_imm8(imm8 as u32, true),
            _ => return None,
        },
    })
}

/// Data processing on SIMD & FP registers.
fn simd_fp(w: u32) -> Insn {
    let rd = bits(w, 4, 0) as u8;
    let rn = bits(w, 9, 5) as u8;
    let rm = bits(w, 20, 16) as u8;
    // FMOV X <-> V.D[1]: sf=1, type=10, rmode=01, opcode 110/111.
    if w & 0xfffe_fc00 == 0x9eae_0000 {
        return if bit(w, 16) {
            Insn::FmovFromGp { sf: true, top: true, rd, rn: Reg::zr(rn as u32) }
        } else {
            Insn::FmovToGp { sf: true, top: true, rd: Reg::zr(rd as u32), rn }
        };
    }
    // Scalar floating point: M=0, S=0, bits 28:24 = 11110 (or 11111: 3-source).
    if bit(w, 30) == false && bits(w, 28, 25) == 0b1111 && !bit(w, 29) {
        let ftype = bits(w, 23, 22);
        if ftype > 1 {
            return Insn::Undefined(w); // half precision: later
        }
        let dbl = ftype == 1;
        if bit(w, 24) {
            if bit(w, 31) {
                return Insn::Undefined(w);
            }
            return Insn::Fp3 { dbl, neg_a: bit(w, 21), neg_p: bit(w, 21) != bit(w, 15), rd, rn, rm, ra: bits(w, 14, 10) as u8 };
        }
        if !bit(w, 21) {
            return Insn::Undefined(w); // fixed-point conversions: later
        }
        if bits(w, 15, 10) == 0 {
            // Conversions between floating point and integer.
            let sf = bit(w, 31);
            let rmode = bits(w, 20, 19);
            let opcode = bits(w, 18, 16);
            let (round, unsigned) = match (rmode, opcode) {
                (0, 0) => (Round::Nearest, false),
                (0, 1) => (Round::Nearest, true),
                (1, 0) => (Round::Up, false),
                (1, 1) => (Round::Up, true),
                (2, 0) => (Round::Down, false),
                (2, 1) => (Round::Down, true),
                (3, 0) => (Round::Zero, false),
                (3, 1) => (Round::Zero, true),
                (0, 4) => (Round::Away, false),
                (0, 5) => (Round::Away, true),
                (0, 2) | (0, 3) => {
                    return Insn::IntToFp { sf, dbl, unsigned: opcode == 3, rd, rn: Reg::zr(rn as u32) };
                }
                (0, 6) if sf == dbl => return Insn::FmovToGp { sf, top: false, rd: Reg::zr(rd as u32), rn },
                (0, 7) if sf == dbl => return Insn::FmovFromGp { sf, top: false, rd, rn: Reg::zr(rn as u32) },
                _ => return Insn::Undefined(w),
            };
            return Insn::FpToInt { sf, dbl, unsigned, round, rd: Reg::zr(rd as u32), rn };
        }
        if bits(w, 14, 10) == 0b10000 {
            let op = match bits(w, 20, 15) {
                0 => Fp1Op::Mov,
                1 => Fp1Op::Abs,
                2 => Fp1Op::Neg,
                3 => Fp1Op::Sqrt,
                4 if dbl => return Insn::FpCvt { to_dbl: false, rd, rn },
                5 if !dbl => return Insn::FpCvt { to_dbl: true, rd, rn },
                8 => Fp1Op::Rint(Round::Nearest),
                9 => Fp1Op::Rint(Round::Up),
                10 => Fp1Op::Rint(Round::Down),
                11 => Fp1Op::Rint(Round::Zero),
                12 => Fp1Op::Rint(Round::Away),
                14 | 15 => Fp1Op::Rint(Round::Current),
                _ => return Insn::Undefined(w),
            };
            return Insn::Fp1 { dbl, op, rd, rn };
        }
        if bits(w, 13, 10) == 0b1000 && bits(w, 15, 14) == 0 && bits(w, 2, 0) == 0 {
            let zero = bit(w, 3);
            return Insn::FpCmp { dbl, rn, rm: if zero { None } else { Some(rm) } };
        }
        if bits(w, 12, 10) == 0b100 && bits(w, 9, 5) == 0 {
            return Insn::FpImm { dbl, rd, bits: fp_imm8(bits(w, 20, 13), dbl) };
        }
        match bits(w, 11, 10) {
            0b01 => {
                return Insn::FpCcmp { dbl, rn, rm, nzcv: bits(w, 3, 0) as u8, cond: bits(w, 15, 12) as u8 };
            }
            0b10 => {
                let op = match bits(w, 15, 12) {
                    0 => Fp2Op::Mul,
                    1 => Fp2Op::Div,
                    2 => Fp2Op::Add,
                    3 => Fp2Op::Sub,
                    4 => Fp2Op::Max,
                    5 => Fp2Op::Min,
                    6 => Fp2Op::MaxNm,
                    7 => Fp2Op::MinNm,
                    8 => Fp2Op::Nmul,
                    _ => return Insn::Undefined(w),
                };
                return Insn::Fp2 { dbl, op, rd, rn, rm };
            }
            0b11 => return Insn::FpCsel { dbl, rd, rn, rm, cond: bits(w, 15, 12) as u8 },
            _ => return Insn::Undefined(w),
        }
    }
    let q = bit(w, 30);
    // Advanced SIMD modified immediate (MOVI, MVNI, ORR/BIC immediate, FMOV).
    if w & 0x9ff8_0400 == 0x0f00_0400 {
        let op = bits(w, 29, 29);
        let cmode = bits(w, 15, 12);
        let imm8 = (bits(w, 18, 16) << 5) | bits(w, 9, 5);
        let orr_bic = cmode & 1 == 1 && cmode < 12; // ORR/BIC (vector, immediate): later
        if orr_bic || (op == 1 && cmode == 15 && !q) {
            return Insn::Undefined(w);
        }
        let Some(mut imm) = simd_imm(op, cmode, imm8) else { return Insn::Undefined(w) };
        // MVNI: the inverted pattern (op=1 with the 32/16-bit shifted forms).
        if op == 1 && cmode < 14 {
            imm = !imm;
        }
        return Insn::Movi { q, rd, imm };
    }
    // Advanced SIMD copy (DUP, INS, UMOV, SMOV).
    if w & 0x9fe0_8400 == 0x0e00_0400 {
        let imm5 = bits(w, 20, 16);
        let imm4 = bits(w, 14, 11);
        if imm5 & 0xf == 0 {
            return Insn::Undefined(w);
        }
        let size = imm5.trailing_zeros() as u8;
        let index = (imm5 >> (size + 1)) as u8;
        let op = bit(w, 29);
        return match (op, imm4) {
            (false, 0) => Insn::DupElem { q, size, rd, rn, index },
            (false, 1) => Insn::DupGp { q, size, rd, rn: Reg::zr(rn as u32) },
            (false, 3) if q => Insn::InsGp { size, rd, index, rn: Reg::zr(rn as u32) },
            (false, 5) if size < 3 && (q || size < 2) => {
                Insn::MovToGp { sf: q, signed: true, size, rd: Reg::zr(rd as u32), rn, index }
            }
            (false, 7) if (q && size == 3) || (!q && size < 3) => {
                Insn::MovToGp { sf: q, signed: false, size, rd: Reg::zr(rd as u32), rn, index }
            }
            (true, _) if q => Insn::InsElem { size, rd, dst: index, rn, src: (imm4 >> size) as u8 },
            _ => Insn::Undefined(w),
        };
    }
    // Advanced SIMD three same, logical (opcode 00011).
    if w & 0x9f20_fc00 == 0x0e20_1c00 {
        let op = match (bit(w, 29), bits(w, 23, 22)) {
            (false, 0) => VecLogic::And,
            (false, 1) => VecLogic::Bic,
            (false, 2) => VecLogic::Orr,
            (false, _) => VecLogic::Orn,
            (true, 0) => VecLogic::Eor,
            (true, 1) => VecLogic::Bsl,
            (true, 2) => VecLogic::Bit,
            (true, _) => VecLogic::Bif,
        };
        return Insn::VecLogic { q, op, rd, rn, rm };
    }
    Insn::Undefined(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_masks() {
        // and x0, x1, #0xff  -> N=1 immr=0 imms=7
        assert_eq!(decode_bit_masks(true, 7, 0, true), Some(0xff));
        // orr w0, wzr, #0x55555555 -> N=0 immr=0 imms=0b111100
        assert_eq!(decode_bit_masks(false, 0b111100, 0, false), Some(0x5555_5555));
        // 0xffff0000ffff0000: element 32, 16 ones rotated by 16
        assert_eq!(decode_bit_masks(false, 0b001111, 16, true), Some(0xffff_0000_ffff_0000));
        assert_eq!(decode_bit_masks(true, 63, 0, true), None);
    }

    #[test]
    fn common_instructions() {
        // add x0, x1, #16
        assert_eq!(
            decode(0x9100_4020),
            Insn::AddSubImm { sf: true, sub: false, flags: false, rd: Reg::X(0), rn: Reg::X(1), imm: 16 }
        );
        // sub sp, sp, #0x20
        assert_eq!(
            decode(0xd100_83ff),
            Insn::AddSubImm { sf: true, sub: true, flags: false, rd: Reg::Sp, rn: Reg::Sp, imm: 0x20 }
        );
        // cmp x0, x1 (subs xzr, x0, x1)
        assert_eq!(
            decode(0xeb01_001f),
            Insn::AddSubShift {
                sf: true,
                sub: true,
                flags: true,
                rd: Reg::Zr,
                rn: Reg::X(0),
                rm: Reg::X(1),
                shift: Shift::Lsl,
                amount: 0
            }
        );
        // ret
        assert_eq!(decode(0xd65f_03c0), Insn::BranchReg { rn: Reg::X(30), link: false });
        // stp x29, x30, [sp, #-16]!
        assert_eq!(
            decode(0xa9bf_7bfd),
            Insn::Pair { size: 3, op: MemOp::Store, rt: Reg::X(29), rt2: Reg::X(30), rn: Reg::Sp, addr: Addr::Pre(-16) }
        );
        // ldr x0, [x1, #8]
        assert_eq!(
            decode(0xf940_0420),
            Insn::Mem { size: 3, op: MemOp::Load, rt: Reg::X(0), rn: Reg::X(1), addr: Addr::Offset(8) }
        );
        // svc #0
        assert_eq!(decode(0xd400_0001), Insn::Svc { imm: 0 });
        // mov x0, #0x1234 (movz)
        assert_eq!(decode(0xd282_4680), Insn::MovWide { sf: true, op: MovOp::Z, rd: Reg::X(0), imm16: 0x1234, shift: 0 });
        // mrs x0, tpidr_el0
        assert_eq!(decode(0xd53b_d040), Insn::Mrs { rt: Reg::X(0), reg: SysReg::TpidrEl0 });
        // b.ne -8
        assert_eq!(decode(0x54ff_ffc1), Insn::BCond { offset: -8, cond: 1 });
        // fadd s0, s1, s2
        assert_eq!(decode(0x1e22_2820), Insn::Fp2 { dbl: false, op: Fp2Op::Add, rd: 0, rn: 1, rm: 2 });
        // fmul d3, d4, d5
        assert_eq!(decode(0x1e65_0883), Insn::Fp2 { dbl: true, op: Fp2Op::Mul, rd: 3, rn: 4, rm: 5 });
        // ldr q0, [x1, #16]
        assert_eq!(decode(0x3dc0_0420), Insn::FpMem { size: 4, load: true, rt: 0, rn: Reg::X(1), addr: Addr::Offset(16) });
        // stp d8, d9, [sp, #-16]!
        assert_eq!(
            decode(0x6dbf_27e8),
            Insn::FpPair { size: 3, load: false, rt: 8, rt2: 9, rn: Reg::Sp, addr: Addr::Pre(-16) }
        );
        // fcmp s0, #0.0
        assert_eq!(decode(0x1e20_2008), Insn::FpCmp { dbl: false, rn: 0, rm: None });
        // fmov s0, #1.0
        assert_eq!(decode(0x1e2e_1000), Insn::FpImm { dbl: false, rd: 0, bits: 0x3f80_0000 });
        // fmov d0, #-2.5
        assert_eq!(decode(0x1e70_9000), Insn::FpImm { dbl: true, rd: 0, bits: (-2.5f64).to_bits() });
        // fcvtzs w0, s1
        assert_eq!(
            decode(0x1e38_0020),
            Insn::FpToInt { sf: false, dbl: false, unsigned: false, round: Round::Zero, rd: Reg::X(0), rn: 1 }
        );
        // scvtf d0, x1
        assert_eq!(decode(0x9e62_0020), Insn::IntToFp { sf: true, dbl: true, unsigned: false, rd: 0, rn: Reg::X(1) });
        // movi v0.2d, #0
        assert_eq!(decode(0x6f00_e400), Insn::Movi { q: true, rd: 0, imm: 0 });
        // mov v0.16b, v1.16b (orr)
        assert_eq!(decode(0x4ea1_1c20), Insn::VecLogic { q: true, op: VecLogic::Orr, rd: 0, rn: 1, rm: 1 });
        // mov w0, v1.s[1] (umov)
        assert_eq!(
            decode(0x0e0c_3c20),
            Insn::MovToGp { sf: false, signed: false, size: 2, rd: Reg::X(0), rn: 1, index: 1 }
        );
        // fmov x0, d1
        assert_eq!(decode(0x9e66_0020), Insn::FmovToGp { sf: true, top: false, rd: Reg::X(0), rn: 1 });
    }
}
