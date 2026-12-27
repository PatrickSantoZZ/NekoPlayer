//! A small x86-64 assembler: exactly the instructions the translator emits.
//!
//! `w` selects the operand size: true = 64-bit, false = 32-bit (which zeroes
//! the upper half of the destination, like A64's W registers). Memory
//! operands are always [base + disp32].

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum R {
    Rax = 0,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
}

impl R {
    #[inline]
    fn low(self) -> u8 {
        self as u8 & 7
    }
    #[inline]
    fn ext(self) -> bool {
        self as u8 >= 8
    }
}

/// x86 condition codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cc {
    O = 0,
    No = 1,
    B = 2,
    Ae = 3,
    E = 4,
    Ne = 5,
    Be = 6,
    A = 7,
    S = 8,
    Ns = 9,
    P = 0xa,
    Np = 0xb,
    L = 0xc,
    Ge = 0xd,
    Le = 0xe,
    G = 0xf,
}

impl Cc {
    pub fn not(self) -> Cc {
        // Condition codes come in pairs that differ in the lowest bit.
        unsafe { std::mem::transmute(self as u8 ^ 1) }
    }
}

/// Two-operand ALU operations (the /digit of 0x81 and the opcode base).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Alu {
    Add = 0,
    Or = 1,
    Adc = 2,
    Sbb = 3,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Sh {
    Rol = 0,
    Ror = 1,
    Shl = 4,
    Shr = 5,
    Sar = 7,
}

/// A memory operand: [base + index << scale + disp].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mem {
    pub base: R,
    pub index: Option<(R, u8)>,
    pub disp: i32,
}

impl Mem {
    pub fn at(base: R, disp: i32) -> Mem {
        Mem { base, index: None, disp }
    }
}

/// Position of a rel32 field to patch once its target is known.
#[derive(Clone, Copy, Debug)]
pub struct Fixup(usize);

/// Offset of a jump's rel32 field in the code buffer.
pub fn link_offset(f: Fixup) -> usize {
    f.0
}

#[derive(Default)]
pub struct Asm {
    pub buf: Vec<u8>,
}

impl Asm {
    pub fn pos(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    fn b(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    fn d32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// REX prefix if needed. `byte_reg`: an 8-bit operand register that needs
    /// REX to mean SPL/BPL/SIL/DIL instead of AH/CH/DH/BH.
    fn rex(&mut self, w: bool, reg: Option<R>, rm: Option<R>, byte_regs: bool) {
        let r = reg.is_some_and(|r| r.ext());
        let b = rm.is_some_and(|r| r.ext());
        let needs_byte = byte_regs && [reg, rm].iter().flatten().any(|r| (4..8).contains(&(*r as u8)));
        if w || r || b || needs_byte {
            self.b(0x40 | (w as u8) << 3 | (r as u8) << 2 | b as u8);
        }
    }

    fn modrm_rr(&mut self, reg: u8, rm: R) {
        self.b(0xc0 | (reg & 7) << 3 | rm.low());
    }

    /// ModRM for [base + disp32] (SIB for rsp/r12 bases).
    fn modrm_mem(&mut self, reg: u8, base: R, disp: i32) {
        self.b(0x80 | (reg & 7) << 3 | base.low());
        if base.low() == 4 {
            self.b(0x24);
        }
        self.d32(disp);
    }

    // ----- moves -----

    pub fn mov_rr(&mut self, w: bool, dst: R, src: R) {
        self.rex(w, Some(src), Some(dst), false);
        self.b(0x89);
        self.modrm_rr(src as u8, dst);
    }

    /// dst = imm (zero-extended 32-bit, or a full 64-bit immediate).
    pub fn mov_ri(&mut self, dst: R, imm: u64) {
        if imm <= u32::MAX as u64 {
            self.rex(false, None, Some(dst), false);
            self.b(0xb8 + dst.low());
            self.d32(imm as u32 as i32);
        } else if (imm as i64) >= i32::MIN as i64 && (imm as i64) < 0 {
            // mov r64, simm32
            self.rex(true, None, Some(dst), false);
            self.b(0xc7);
            self.modrm_rr(0, dst);
            self.d32(imm as i64 as i32);
        } else {
            self.rex(true, None, Some(dst), false);
            self.b(0xb8 + dst.low());
            self.buf.extend_from_slice(&imm.to_le_bytes());
        }
    }

    /// REX for an instruction with a memory operand.
    fn rex_m(&mut self, w: bool, reg: Option<R>, m: Mem, byte_regs: bool) {
        let r = reg.is_some_and(|r| r.ext());
        let x = m.index.is_some_and(|(i, _)| i.ext());
        let b = m.base.ext();
        let needs_byte = byte_regs && reg.is_some_and(|r| (4..8).contains(&(r as u8)));
        if w || r || x || b || needs_byte {
            self.b(0x40 | (w as u8) << 3 | (r as u8) << 2 | (x as u8) << 1 | b as u8);
        }
    }

    /// ModRM (+ SIB, displacement) for a memory operand.
    fn modrm_m(&mut self, reg: u8, m: Mem) {
        let short = (-128..128).contains(&m.disp);
        // rbp/r13 as base cannot go without a displacement; use disp8 = 0.
        let md = if short { 0x40 } else { 0x80 };
        match m.index {
            None => {
                self.b(md | (reg & 7) << 3 | m.base.low());
                if m.base.low() == 4 {
                    self.b(0x24);
                }
            }
            Some((index, scale)) => {
                assert!(index != R::Rsp && scale <= 3);
                self.b(md | (reg & 7) << 3 | 4);
                self.b(scale << 6 | index.low() << 3 | m.base.low());
            }
        }
        if short {
            self.b(m.disp as i8 as u8);
        } else {
            self.d32(m.disp);
        }
    }

    /// dst = [m], 8 << size bits, zero-extended.
    pub fn load_m(&mut self, size: u8, dst: R, m: Mem) {
        self.rex_m(size == 3, Some(dst), m, false);
        match size {
            0 => {
                self.b(0x0f);
                self.b(0xb6);
            }
            1 => {
                self.b(0x0f);
                self.b(0xb7);
            }
            _ => self.b(0x8b),
        }
        self.modrm_m(dst as u8, m);
    }

    /// dst = [m], sign-extended to 64 (`w`) or 32 bits.
    pub fn load_sx_m(&mut self, size: u8, w: bool, dst: R, m: Mem) {
        self.rex_m(w, Some(dst), m, false);
        match size {
            0 => {
                self.b(0x0f);
                self.b(0xbe);
            }
            1 => {
                self.b(0x0f);
                self.b(0xbf);
            }
            _ => self.b(0x63), // movsxd (needs w)
        }
        self.modrm_m(dst as u8, m);
    }

    /// [m] = src, 8 << size bits.
    pub fn store_m(&mut self, size: u8, m: Mem, src: R) {
        if size == 1 {
            self.b(0x66);
        }
        self.rex_m(size == 3, Some(src), m, size == 0);
        self.b(if size == 0 { 0x88 } else { 0x89 });
        self.modrm_m(src as u8, m);
    }

    /// lock cmpxchg [m], src (8 << size bits): stores src if [m] equals
    /// al/ax/eax/rax (ZF = 1), else loads [m] into it (ZF = 0).
    pub fn lock_cmpxchg(&mut self, size: u8, m: Mem, src: R) {
        self.b(0xf0);
        if size == 1 {
            self.b(0x66);
        }
        self.rex_m(size == 3, Some(src), m, size == 0);
        self.b(0x0f);
        self.b(if size == 0 { 0xb0 } else { 0xb1 });
        self.modrm_m(src as u8, m);
    }

    /// xchg [m], src (1 << size bytes; implicitly locked).
    pub fn xchg_m(&mut self, size: u8, m: Mem, src: R) {
        if size == 1 {
            self.b(0x66);
        }
        self.rex_m(size == 3, Some(src), m, size == 0);
        self.b(if size == 0 { 0x86 } else { 0x87 });
        self.modrm_m(src as u8, m);
    }

    /// lock xadd [m], src (1 << size bytes): src gets the old value.
    pub fn lock_xadd(&mut self, size: u8, m: Mem, src: R) {
        self.b(0xf0);
        if size == 1 {
            self.b(0x66);
        }
        self.rex_m(size == 3, Some(src), m, size == 0);
        self.b(0x0f);
        self.b(if size == 0 { 0xc0 } else { 0xc1 });
        self.modrm_m(src as u8, m);
    }

    /// lock cmpxchg16b [m]: rdx:rax compared, rcx:rbx stored if equal (ZF).
    pub fn lock_cmpxchg16b(&mut self, m: Mem) {
        self.b(0xf0);
        self.rex_m(true, None, m, false);
        self.b(0x0f);
        self.b(0xc7);
        self.modrm_m(1, m);
    }

    /// lea dst, [m] (32-bit result unless `w`). Leaves the flags alone.
    pub fn lea_m(&mut self, w: bool, dst: R, m: Mem) {
        self.rex_m(w, Some(dst), m, false);
        self.b(0x8d);
        self.modrm_m(dst as u8, m);
    }

    /// dst = [base + disp], 8 << size bits, zero-extended.
    pub fn load(&mut self, size: u8, dst: R, base: R, disp: i32) {
        self.load_m(size, dst, Mem::at(base, disp));
    }

    /// dst = [base + disp], sign-extended to 64 (`w`) or 32 bits.
    pub fn load_sx(&mut self, size: u8, w: bool, dst: R, base: R, disp: i32) {
        self.load_sx_m(size, w, dst, Mem::at(base, disp));
    }

    /// [base + disp] = src, 8 << size bits.
    pub fn store(&mut self, size: u8, base: R, disp: i32, src: R) {
        self.store_m(size, Mem::at(base, disp), src);
    }

    /// mov dword [base + disp], imm32
    pub fn store_imm32(&mut self, base: R, disp: i32, imm: i32) {
        self.rex_m(false, None, Mem::at(base, disp), false);
        self.b(0xc7);
        self.modrm_m(0, Mem::at(base, disp));
        self.d32(imm);
    }

    /// test r, imm32 (sign-extended for 64-bit)
    pub fn test_ri(&mut self, w: bool, r: R, imm: i32) {
        self.rex(w, None, Some(r), false);
        self.b(0xf7);
        self.modrm_rr(0, r);
        self.d32(imm);
    }

    pub fn lea(&mut self, dst: R, base: R, disp: i32) {
        self.rex(true, Some(dst), Some(base), false);
        self.b(0x8d);
        self.modrm_mem(dst as u8, base, disp);
    }

    /// lea dst, [base + index << scale + disp] (32-bit result unless `w`).
    /// Leaves the flags alone.
    pub fn lea_sib(&mut self, w: bool, dst: R, base: R, index: R, scale: u8, disp: i32) {
        assert!(index != R::Rsp && scale <= 3);
        let rex = 0x40 | (w as u8) << 3 | (dst.ext() as u8) << 2 | (index.ext() as u8) << 1 | base.ext() as u8;
        if rex != 0x40 {
            self.b(rex);
        }
        self.b(0x8d);
        self.b(0x84 | dst.low() << 3); // mod=10 (disp32), rm=100 (SIB)
        self.b(scale << 6 | index.low() << 3 | base.low());
        self.d32(disp);
    }

    /// lea dst, [base + disp] with a 32-bit result unless `w`. No flags.
    pub fn lea_w(&mut self, w: bool, dst: R, base: R, disp: i32) {
        self.rex(w, Some(dst), Some(base), false);
        self.b(0x8d);
        self.modrm_mem(dst as u8, base, disp);
    }

    // ----- extensions on registers -----

    /// movzx dst32, src8/16
    pub fn movzx(&mut self, size: u8, dst: R, src: R) {
        self.rex(false, Some(dst), Some(src), size == 0);
        self.b(0x0f);
        self.b(if size == 0 { 0xb6 } else { 0xb7 });
        self.modrm_rr(dst as u8, src);
    }

    /// movsx dst, src8/16/32 (to 64 bits if `w`)
    pub fn movsx(&mut self, size: u8, w: bool, dst: R, src: R) {
        self.rex(w, Some(dst), Some(src), size == 0);
        match size {
            0 => {
                self.b(0x0f);
                self.b(0xbe);
            }
            1 => {
                self.b(0x0f);
                self.b(0xbf);
            }
            _ => self.b(0x63),
        }
        self.modrm_rr(dst as u8, src);
    }

    // ----- arithmetic -----

    pub fn alu_rr(&mut self, op: Alu, w: bool, dst: R, src: R) {
        self.rex(w, Some(src), Some(dst), false);
        self.b((op as u8) << 3 | 1);
        self.modrm_rr(src as u8, dst);
    }

    pub fn alu_ri(&mut self, op: Alu, w: bool, dst: R, imm: i32) {
        self.rex(w, None, Some(dst), false);
        if (-128..128).contains(&imm) {
            self.b(0x83);
            self.modrm_rr(op as u8, dst);
            self.b(imm as i8 as u8);
        } else {
            self.b(0x81);
            self.modrm_rr(op as u8, dst);
            self.d32(imm);
        }
    }

    pub fn test_rr(&mut self, w: bool, a: R, b: R) {
        self.rex(w, Some(b), Some(a), false);
        self.b(0x85);
        self.modrm_rr(b as u8, a);
    }

    pub fn shift_ri(&mut self, op: Sh, w: bool, dst: R, amount: u8) {
        self.rex(w, None, Some(dst), false);
        self.b(0xc1);
        self.modrm_rr(op as u8, dst);
        self.b(amount);
    }

    /// Shift by cl.
    pub fn shift_cl(&mut self, op: Sh, w: bool, dst: R) {
        self.rex(w, None, Some(dst), false);
        self.b(0xd3);
        self.modrm_rr(op as u8, dst);
    }

    /// shrd dst, src, imm: dst = (dst >> imm) | (src << (size - imm)).
    pub fn shrd(&mut self, w: bool, dst: R, src: R, imm: u8) {
        self.rex(w, Some(src), Some(dst), false);
        self.b(0x0f);
        self.b(0xac);
        self.modrm_rr(src as u8, dst);
        self.b(imm);
    }

    /// F7 group: 2 not, 3 neg, 4 mul, 5 imul, 6 div, 7 idiv.
    pub fn f7(&mut self, digit: u8, w: bool, rm: R) {
        self.rex(w, None, Some(rm), false);
        self.b(0xf7);
        self.modrm_rr(digit, rm);
    }

    pub fn imul_rr(&mut self, w: bool, dst: R, src: R) {
        self.rex(w, Some(dst), Some(src), false);
        self.b(0x0f);
        self.b(0xaf);
        self.modrm_rr(dst as u8, src);
    }

    pub fn bswap(&mut self, w: bool, r: R) {
        self.rex(w, None, Some(r), false);
        self.b(0x0f);
        self.b(0xc8 + r.low());
    }

    /// lzcnt (0xbd), tzcnt (0xbc), popcnt (0xb8).
    pub fn f3_0f(&mut self, op: u8, w: bool, dst: R, src: R) {
        self.b(0xf3);
        self.rex(w, Some(dst), Some(src), false);
        self.b(0x0f);
        self.b(op);
        self.modrm_rr(dst as u8, src);
    }

    /// bt base, offset (32-bit): CF = bit `offset` of `base`.
    pub fn bt_rr(&mut self, base: R, offset: R) {
        self.rex(false, Some(offset), Some(base), false);
        self.b(0x0f);
        self.b(0xa3);
        self.modrm_rr(offset as u8, base);
    }

    /// bt r64, imm8
    pub fn bt_ri(&mut self, r: R, bit: u8) {
        self.rex(true, None, Some(r), false);
        self.b(0x0f);
        self.b(0xba);
        self.modrm_rr(4, r);
        self.b(bit);
    }

    pub fn setcc(&mut self, cc: Cc, dst: R) {
        self.rex(false, None, Some(dst), true);
        self.b(0x0f);
        self.b(0x90 + cc as u8);
        self.modrm_rr(0, dst);
    }

    pub fn cmov(&mut self, cc: Cc, w: bool, dst: R, src: R) {
        self.rex(w, Some(dst), Some(src), false);
        self.b(0x0f);
        self.b(0x40 + cc as u8);
        self.modrm_rr(dst as u8, src);
    }

    // ----- control flow -----

    pub fn jcc(&mut self, cc: Cc) -> Fixup {
        self.b(0x0f);
        self.b(0x80 + cc as u8);
        let f = Fixup(self.pos());
        self.d32(0);
        f
    }

    pub fn jmp(&mut self) -> Fixup {
        self.b(0xe9);
        let f = Fixup(self.pos());
        self.d32(0);
        f
    }

    /// One NOP instruction of `n` bytes (0..=8).
    pub fn nop(&mut self, n: usize) {
        const NOPS: [&[u8]; 9] = [
            &[],
            &[0x90],
            &[0x66, 0x90],
            &[0x0f, 0x1f, 0x00],
            &[0x0f, 0x1f, 0x40, 0x00],
            &[0x0f, 0x1f, 0x44, 0x00, 0x00],
            &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
            &[0x0f, 0x1f, 0x80, 0x00, 0x00, 0x00, 0x00],
            &[0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        ];
        self.buf.extend_from_slice(NOPS[n]);
    }

    /// Pads with one NOP to a multiple of `n` (a power of two up to 8).
    pub fn align(&mut self, n: usize) {
        let pad = self.pos().wrapping_neg() & (n - 1);
        self.nop(pad);
    }

    /// A jump whose rel32 field is 4-byte aligned (when the code is placed
    /// at an address aligned to 4), so another thread may repoint it with
    /// one atomic store while this code runs.
    pub fn jmp_aligned(&mut self) -> Fixup {
        let pad = (self.pos() + 1).wrapping_neg() & 3;
        self.nop(pad);
        self.jmp()
    }

    /// Points a jump at the current position.
    pub fn bind(&mut self, f: Fixup) {
        self.bind_to(f, self.pos());
    }

    pub fn bind_to(&mut self, f: Fixup, target: usize) {
        let rel = target as i64 - (f.0 as i64 + 4);
        self.buf[f.0..f.0 + 4].copy_from_slice(&(rel as i32).to_le_bytes());
    }

    /// `op reg, [base + disp]` (e.g. cmp rax, [rdx+0]).
    pub fn alu_rm(&mut self, op: Alu, w: bool, reg: R, base: R, disp: i32) {
        self.rex(w, Some(reg), Some(base), false);
        self.b((op as u8) << 3 | 3);
        self.modrm_mem(reg as u8, base, disp);
    }

    /// jmp qword [base + disp]
    pub fn jmp_mem(&mut self, base: R, disp: i32) {
        self.rex(false, None, Some(base), false);
        self.b(0xff);
        self.modrm_mem(4, base, disp);
    }

    /// call rel32 (bind the fixup to the target).
    pub fn call_rel(&mut self) -> Fixup {
        self.b(0xe8);
        let f = Fixup(self.pos());
        self.d32(0);
        f
    }

    /// call rel32 with its rel32 field 4-byte aligned (see `jmp_aligned`):
    /// patchable while other threads run the code.
    pub fn call_aligned(&mut self) -> Fixup {
        let pad = (self.pos() + 1).wrapping_neg() & 3;
        self.nop(pad);
        self.call_rel()
    }

    /// ret imm16: return, then drop `n` more bytes of stack.
    pub fn ret_imm(&mut self, n: u16) {
        self.b(0xc2);
        self.buf.extend_from_slice(&n.to_le_bytes());
    }

    pub fn call_r(&mut self, r: R) {
        self.rex(false, None, Some(r), false);
        self.b(0xff);
        self.modrm_rr(2, r);
    }

    pub fn push(&mut self, r: R) {
        self.rex(false, None, Some(r), false);
        self.b(0x50 + r.low());
    }

    pub fn pop(&mut self, r: R) {
        self.rex(false, None, Some(r), false);
        self.b(0x58 + r.low());
    }

    /// cqo (64-bit) / cdq (32-bit): sign of rax/eax into rdx/edx.
    pub fn cqo(&mut self, w: bool) {
        if w {
            self.b(0x48);
        }
        self.b(0x99);
    }

    /// AH = SF ZF - AF - PF - CF
    pub fn lahf(&mut self) {
        self.b(0x9f);
    }

    /// SF ZF AF PF CF from AH (OF unchanged).
    pub fn sahf(&mut self) {
        self.b(0x9e);
    }

    /// add al, imm8 (sets OF when al + imm overflows as signed bytes).
    pub fn add_al(&mut self, imm: u8) {
        self.b(0x04);
        self.b(imm);
    }

    /// mov ax, [base + disp] / mov [base + disp], ax
    pub fn load16(&mut self, dst: R, base: R, disp: i32) {
        self.b(0x66);
        self.rex(false, Some(dst), Some(base), false);
        self.b(0x8b);
        self.modrm_mem(dst as u8, base, disp);
    }

    // ----- SSE. xmm registers are numbers 0..15. -----

    /// [prefix] [REX] 0F op... with ModRM reg = `reg`, rm = register `rm`.
    fn sse_rr(&mut self, prefix: Option<u8>, w: bool, op: &[u8], reg: u8, rm: u8) {
        if let Some(p) = prefix {
            self.b(p);
        }
        let rex = 0x40 | (w as u8) << 3 | ((reg >= 8) as u8) << 2 | (rm >= 8) as u8;
        if rex != 0x40 {
            self.b(rex);
        }
        self.b(0x0f);
        for &o in op {
            self.b(o);
        }
        self.b(0xc0 | (reg & 7) << 3 | (rm & 7));
    }

    /// The same with a memory operand.
    fn sse_rm(&mut self, prefix: Option<u8>, w: bool, op: &[u8], reg: u8, m: Mem) {
        if let Some(p) = prefix {
            self.b(p);
        }
        let x = m.index.is_some_and(|(i, _)| i.ext());
        let rex = 0x40 | (w as u8) << 3 | ((reg >= 8) as u8) << 2 | (x as u8) << 1 | m.base.ext() as u8;
        if rex != 0x40 {
            self.b(rex);
        }
        self.b(0x0f);
        for &o in op {
            self.b(o);
        }
        self.modrm_m(reg, m);
    }

    /// movaps xmm, xmm (whole register).
    pub fn movaps(&mut self, dst: u8, src: u8) {
        if dst != src {
            self.sse_rr(None, false, &[0x28], dst, src);
        }
    }

    pub fn movups_load(&mut self, dst: u8, m: Mem) {
        self.sse_rm(None, false, &[0x10], dst, m);
    }

    pub fn movups_store(&mut self, m: Mem, src: u8) {
        self.sse_rm(None, false, &[0x11], src, m);
    }

    /// movd/movq xmm, r32/r64 (upper bits of xmm zeroed).
    pub fn movd_to_xmm(&mut self, w: bool, dst: u8, src: R) {
        self.sse_rr(Some(0x66), w, &[0x6e], dst, src as u8);
    }

    /// movd/movq r32/r64, xmm.
    pub fn movd_from_xmm(&mut self, w: bool, dst: R, src: u8) {
        self.sse_rr(Some(0x66), w, &[0x7e], src, dst as u8);
    }

    /// movd xmm, m32 / movq xmm, m64 (upper bits zeroed).
    pub fn load_xmm(&mut self, dbl: bool, dst: u8, m: Mem) {
        if dbl {
            self.sse_rm(Some(0xf3), false, &[0x7e], dst, m);
        } else {
            self.sse_rm(Some(0x66), false, &[0x6e], dst, m);
        }
    }

    /// movd m32, xmm / movq m64, xmm.
    pub fn store_xmm(&mut self, dbl: bool, m: Mem, src: u8) {
        if dbl {
            self.sse_rm(Some(0x66), false, &[0xd6], src, m);
        } else {
            self.sse_rm(Some(0x66), false, &[0x7e], src, m);
        }
    }

    /// movq xmm, xmm: the low 64 bits, upper 64 zeroed.
    pub fn movq_xx(&mut self, dst: u8, src: u8) {
        self.sse_rr(Some(0xf3), false, &[0x7e], dst, src);
    }

    /// insertps dst, src, 0x0e: dst = [src[31:0], 0, 0, 0].
    pub fn movss_zero_upper(&mut self, dst: u8, src: u8) {
        self.sse_rr(Some(0x66), false, &[0x3a, 0x21], dst, src);
        self.b(0x0e);
    }

    /// Scalar arithmetic: 0x58 add, 0x59 mul, 0x5c sub, 0x5e div, 0x5d min,
    /// 0x5f max, 0x51 sqrt, 0x5a convert (ss->sd or sd->ss).
    pub fn sse_scalar(&mut self, op: u8, dbl: bool, dst: u8, src: u8) {
        self.sse_rr(Some(if dbl { 0xf2 } else { 0xf3 }), false, &[op], dst, src);
    }

    /// ucomiss / ucomisd a, b
    pub fn ucomis(&mut self, dbl: bool, a: u8, b: u8) {
        self.sse_rr(if dbl { Some(0x66) } else { None }, false, &[0x2e], a, b);
    }

    /// Bitwise on whole registers: 0x54 and, 0x55 andn (dst = !dst & src),
    /// 0x56 or, 0x57 xor.
    pub fn sse_logic(&mut self, op: u8, dst: u8, src: u8) {
        self.sse_rr(None, false, &[op], dst, src);
    }

    /// punpcklqdq dst, src: dst = [dst.lo, src.lo].
    pub fn punpcklqdq(&mut self, dst: u8, src: u8) {
        self.sse_rr(Some(0x66), false, &[0x6c], dst, src);
    }

    /// cvtsi2ss / cvtsi2sd xmm, r32/r64
    pub fn cvtsi2s(&mut self, dbl: bool, w: bool, dst: u8, src: R) {
        self.sse_rr(Some(if dbl { 0xf2 } else { 0xf3 }), w, &[0x2a], dst, src as u8);
    }

    /// cvttss2si / cvttsd2si r32/r64, xmm (truncating).
    pub fn cvtts2si(&mut self, dbl: bool, w: bool, dst: R, src: u8) {
        self.sse_rr(Some(if dbl { 0xf2 } else { 0xf3 }), w, &[0x2c], dst as u8, src);
    }

    /// roundss / roundsd dst, src, mode (0 nearest, 1 down, 2 up, 3 zero;
    /// precision exception suppressed).
    pub fn round_s(&mut self, dbl: bool, dst: u8, src: u8, mode: u8) {
        self.sse_rr(Some(0x66), false, &[0x3a, if dbl { 0x0b } else { 0x0a }], dst, src);
        self.b(8 | mode);
    }

    /// pextrq r64, xmm, 1
    pub fn pextrq_hi(&mut self, dst: R, src: u8) {
        self.sse_rr(Some(0x66), true, &[0x3a, 0x16], src, dst as u8);
        self.b(1);
    }

    /// pextrd r32, xmm, lane
    pub fn pextrd(&mut self, dst: R, src: u8, lane: u8) {
        self.sse_rr(Some(0x66), false, &[0x3a, 0x16], src, dst as u8);
        self.b(lane);
    }

    /// pinsrd xmm, r32, lane
    pub fn pinsrd(&mut self, dst: u8, src: R, lane: u8) {
        self.sse_rr(Some(0x66), false, &[0x3a, 0x22], dst, src as u8);
        self.b(lane);
    }

    /// pinsrq xmm, r64, 1
    pub fn pinsrq_hi(&mut self, dst: u8, src: R) {
        self.sse_rr(Some(0x66), true, &[0x3a, 0x22], dst, src as u8);
        self.b(1);
    }

    /// Any SSE register-register instruction: [prefix] 0F `ops` /r.
    pub fn sse(&mut self, prefix: Option<u8>, ops: &[u8], dst: u8, src: u8) {
        self.sse_rr(prefix, false, ops, dst, src);
    }

    /// The same with an 8-bit immediate after the ModRM byte.
    pub fn sse_imm(&mut self, prefix: Option<u8>, ops: &[u8], dst: u8, src: u8, imm: u8) {
        self.sse_rr(prefix, false, ops, dst, src);
        self.b(imm);
    }

    /// An SSE register-register instruction with REX.W `w` and an 8-bit
    /// immediate (pinsrq, pextrw r32 ...); `reg` / `rm` as ModRM fields.
    pub fn sse_w_imm(&mut self, prefix: Option<u8>, w: bool, ops: &[u8], reg: u8, rm: u8, imm: u8) {
        self.sse_rr(prefix, w, ops, reg, rm);
        self.b(imm);
    }

    /// Three-operand VEX.128 instruction `d = a op b` (registers), opcode map
    /// `map` (1 = 0F, 2 = 0F38, 3 = 0F3A), `pp` (0 none, 1 = 66, 2 = F3,
    /// 3 = F2), `w` = VEX.W.
    pub fn vex_rr(&mut self, map: u8, pp: u8, w: bool, op: u8, d: u8, a: u8, b: u8) {
        self.b(0xc4);
        self.b((((d >> 3) ^ 1) << 7) | (1 << 6) | (((b >> 3) ^ 1) << 5) | map);
        self.b(((w as u8) << 7) | ((!a & 15) << 3) | pp);
        self.b(op);
        self.b(0xc0 | ((d & 7) << 3) | (b & 7));
    }

    /// `vex_rr` followed by an 8-bit immediate.
    pub fn vex_rr_imm(&mut self, map: u8, pp: u8, w: bool, op: u8, d: u8, a: u8, b: u8, imm: u8) {
        self.vex_rr(map, pp, w, op, d, a, b);
        self.b(imm);
    }

    /// The same with `b` in memory at `base + disp` (base not rsp/r12).
    pub fn vex_rm(&mut self, map: u8, pp: u8, w: bool, op: u8, d: u8, a: u8, base: R, disp: i32) {
        let b = base as u8;
        assert!(b & 7 != 4, "vex_rm: base needs SIB");
        self.b(0xc4);
        self.b((((d >> 3) ^ 1) << 7) | (1 << 6) | (((b >> 3) ^ 1) << 5) | map);
        self.b(((w as u8) << 7) | ((!a & 15) << 3) | pp);
        self.b(op);
        self.b(0x80 | ((d & 7) << 3) | (b & 7));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    /// Any SSE register-memory instruction.
    pub fn sse_mem(&mut self, prefix: Option<u8>, ops: &[u8], reg: u8, m: Mem) {
        self.sse_rm(prefix, false, ops, reg, m);
    }

    /// The same with an 8-bit immediate (shufps xmm, m128, imm ...).
    pub fn sse_mem_imm(&mut self, prefix: Option<u8>, ops: &[u8], reg: u8, m: Mem, imm: u8) {
        self.sse_rm(prefix, false, ops, reg, m);
        self.b(imm);
    }

    /// VEX.128.66.0F38 fused multiply-add family, register form:
    /// `op` 0xB8 vfmadd231 (d += a*b), 0xBC vfnmadd231 (d -= a*b);
    /// `dbl` selects pd (W1) over ps (W0). Scalar forms: op + 1 (0xB9/0xBD).
    pub fn vfma231(&mut self, op: u8, dbl: bool, d: u8, a: u8, b: u8) {
        self.b(0xc4);
        self.b((((d >> 3) ^ 1) << 7) | (1 << 6) | (((b >> 3) ^ 1) << 5) | 0b00010);
        self.b(((dbl as u8) << 7) | ((!a & 15) << 3) | 0b001);
        self.b(op);
        self.b(0xc0 | ((d & 7) << 3) | (b & 7));
    }

    /// `vfma231` with its last operand in memory at `base + disp` (base not
    /// rsp/r12, which would need a SIB byte).
    pub fn vfma231_mem(&mut self, op: u8, dbl: bool, d: u8, a: u8, base: R, disp: i32) {
        let b = base as u8;
        assert!(b & 7 != 4, "vfma231_mem: base needs SIB");
        self.b(0xc4);
        self.b((((d >> 3) ^ 1) << 7) | (1 << 6) | (((b >> 3) ^ 1) << 5) | 0b00010);
        self.b(((dbl as u8) << 7) | ((!a & 15) << 3) | 0b001);
        self.b(op);
        self.b(0x80 | ((d & 7) << 3) | (b & 7));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    /// VEX.128.0F `op` d, a, [base + disp] (pp: 0 none, 1 66, 2 F3, 3 F2;
    /// map 0F). Unlike legacy SSE, the memory operand needs no alignment.
    pub fn vex_mem(&mut self, pp: u8, op: u8, d: u8, a: u8, base: R, disp: i32) {
        let b = base as u8;
        assert!(b & 7 != 4, "vex_mem: base needs SIB");
        self.b(0xc4);
        self.b((((d >> 3) ^ 1) << 7) | (1 << 6) | (((b >> 3) ^ 1) << 5) | 0b00001);
        self.b(((!a & 15) << 3) | pp);
        self.b(op);
        self.b(0x80 | ((d & 7) << 3) | (b & 7));
        self.buf.extend_from_slice(&disp.to_le_bytes());
    }

    /// mfence: no later load passes an earlier store.
    pub fn mfence(&mut self) {
        self.buf.extend_from_slice(&[0x0f, 0xae, 0xf0]);
    }

    /// lock or dword [rsp], 0: a full barrier for ordinary memory, cheaper
    /// than mfence (what Linux uses for smp_mb on x86-64); [rsp] keeps its value.
    pub fn full_fence(&mut self) {
        self.buf.extend_from_slice(&[0xf0, 0x83, 0x0c, 0x24, 0x00]);
    }

    pub fn pushfq(&mut self) {
        self.b(0x9c);
    }

    pub fn ret(&mut self) {
        self.b(0xc3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(f: impl FnOnce(&mut Asm)) -> Vec<u8> {
        let mut a = Asm::default();
        f(&mut a);
        a.buf
    }

    #[test]
    fn vex_encodings() {
        // vmaxps 0x2a8(%r15), %xmm0, %xmm0 and vminpd 0x10(%r15), %xmm1, %xmm1 (clang).
        assert_eq!(enc(|a| a.vex_mem(0, 0x5f, 0, 0, R::R15, 0x2a8)), [0xc4, 0xc1, 0x78, 0x5f, 0x87, 0xa8, 0x02, 0, 0]);
        assert_eq!(enc(|a| a.vex_mem(1, 0x5d, 1, 1, R::R15, 0x10)), [0xc4, 0xc1, 0x71, 0x5d, 0x8f, 0x10, 0, 0, 0]);
    }

    #[test]
    fn avx2_and_insert_encodings() {
        // References from clang/llvm-objdump.
        assert_eq!(enc(|a| a.vex_rr(2, 1, false, 0x47, 1, 0, 1)), [0xc4, 0xe2, 0x79, 0x47, 0xc9]); // vpsllvd
        assert_eq!(enc(|a| a.vex_rr(2, 1, true, 0x45, 1, 12, 9)), [0xc4, 0xc2, 0x99, 0x45, 0xc9]); // vpsrlvq
        assert_eq!(enc(|a| a.vex_rm(1, 1, false, 0xeb, 0, 1, R::R15, 0x2a8)), [0xc4, 0xc1, 0x71, 0xeb, 0x87, 0xa8, 0x02, 0, 0]);
        assert_eq!(enc(|a| a.vex_rm(1, 1, false, 0xfa, 1, 1, R::R15, 0x10)), [0xc4, 0xc1, 0x71, 0xfa, 0x8f, 0x10, 0, 0, 0]);
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), false, &[0x3a, 0x22], 0, R::Rax as u8, 2)), [0x66, 0x0f, 0x3a, 0x22, 0xc0, 2]);
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), true, &[0x3a, 0x22], 10, R::R9 as u8, 1)), [0x66, 0x4d, 0x0f, 0x3a, 0x22, 0xd1, 1]);
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), false, &[0xc4], 0, R::Rcx as u8, 3)), [0x66, 0x0f, 0xc4, 0xc1, 3]);
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), false, &[0x3a, 0x20], 0, R::Rax as u8, 5)), [0x66, 0x0f, 0x3a, 0x20, 0xc0, 5]);
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), false, &[0xc5], R::Rax as u8, 0, 0)), [0x66, 0x0f, 0xc5, 0xc0, 0]); // pextrw
        assert_eq!(enc(|a| a.sse_w_imm(Some(0x66), false, &[0x3a, 0x14], 0, R::Rax as u8, 0)), [0x66, 0x0f, 0x3a, 0x14, 0xc0, 0]); // pextrb
        assert_eq!(enc(|a| a.sse(Some(0x66), &[0xf6], 0, 1)), [0x66, 0x0f, 0xf6, 0xc1]); // psadbw
        assert_eq!(enc(|a| a.sse(Some(0x66), &[0x38, 0x1e], 0, 3)), [0x66, 0x0f, 0x38, 0x1e, 0xc3]); // pabsd
    }

    #[test]
    fn aligned_jumps_and_nops() {
        for start in 0..8 {
            let mut a = Asm::default();
            a.nop(start);
            assert_eq!(a.pos(), start);
            let f = a.jmp_aligned();
            assert_eq!(link_offset(f) % 4, 0);
            let mut a = Asm::default();
            a.nop(start);
            a.align(8);
            assert_eq!(a.pos() % 8, 0);
            assert!(a.pos() - start < 8);
        }
    }

    #[test]
    fn cmpxchg_encodings() {
        // References from clang/llvm-objdump.
        assert_eq!(enc(|a| a.lock_cmpxchg(3, Mem::at(R::Rdx, 0), R::Rcx)), [0xf0, 0x48, 0x0f, 0xb1, 0x4a, 0x00]);
        assert_eq!(enc(|a| a.lock_cmpxchg(2, Mem::at(R::Rdx, 0), R::R9)), [0xf0, 0x44, 0x0f, 0xb1, 0x4a, 0x00]);
        assert_eq!(enc(|a| a.lock_cmpxchg(1, Mem::at(R::Rdx, 0), R::Rcx)), [0xf0, 0x66, 0x0f, 0xb1, 0x4a, 0x00]);
        assert_eq!(enc(|a| a.lock_cmpxchg(0, Mem::at(R::Rdx, 0), R::Rsi)), [0xf0, 0x40, 0x0f, 0xb0, 0x72, 0x00]);
    }

    #[test]
    fn fma_encodings() {
        // References from clang/llvm-objdump.
        assert_eq!(enc(|a| a.vfma231(0xb8, false, 9, 2, 12)), [0xc4, 0x42, 0x69, 0xb8, 0xcc]);
        assert_eq!(enc(|a| a.vfma231(0xb8, true, 1, 10, 3)), [0xc4, 0xe2, 0xa9, 0xb8, 0xcb]);
        assert_eq!(enc(|a| a.vfma231(0xbc, false, 6, 5, 4)), [0xc4, 0xe2, 0x51, 0xbc, 0xf4]);
        assert_eq!(enc(|a| a.vfma231(0xb9, false, 7, 8, 15)), [0xc4, 0xc2, 0x39, 0xb9, 0xff]);
        // vfmadd231ps xmm0, xmm1, [r15+0x120]
        assert_eq!(enc(|a| a.vfma231_mem(0xb8, false, 0, 1, R::R15, 0x120)), [0xc4, 0xc2, 0x71, 0xb8, 0x87, 0x20, 0x01, 0, 0]);
    }

    #[test]
    fn lane_moves() {
        // pextrd eax, xmm0, 1 / pinsrd xmm1, ecx, 2
        assert_eq!(enc(|a| a.pextrd(R::Rax, 0, 1)), [0x66, 0x0f, 0x3a, 0x16, 0xc0, 0x01]);
        assert_eq!(enc(|a| a.pinsrd(1, R::Rcx, 2)), [0x66, 0x0f, 0x3a, 0x22, 0xc9, 0x02]);
    }

    #[test]
    fn encodings() {
        // mov rax, [r15+0x10]
        assert_eq!(enc(|a| a.load(3, R::Rax, R::R15, 0x10)), [0x49, 0x8b, 0x47, 0x10]);
        assert_eq!(enc(|a| a.load(3, R::Rax, R::R15, 0x100)), [0x49, 0x8b, 0x87, 0, 1, 0, 0]);
        // mov [r15+8], rcx
        assert_eq!(enc(|a| a.store(3, R::R15, 8, R::Rcx)), [0x49, 0x89, 0x4f, 8]);
        // add rax, rcx
        assert_eq!(enc(|a| a.alu_rr(Alu::Add, true, R::Rax, R::Rcx)), [0x48, 0x01, 0xc8]);
        // sub eax, 1
        assert_eq!(enc(|a| a.alu_ri(Alu::Sub, false, R::Rax, 1)), [0x83, 0xe8, 0x01]);
        // sets r8b
        assert_eq!(enc(|a| a.setcc(Cc::S, R::R8)), [0x41, 0x0f, 0x98, 0xc0]);
        // mov byte [rcx+0], sil  (needs REX)
        assert_eq!(enc(|a| a.store(0, R::Rcx, 0, R::Rsi)), [0x40, 0x88, 0x71, 0]);
        // mov byte [rbx + r12], r8b
        assert_eq!(enc(|a| a.store_m(0, Mem { base: R::Rbx, index: Some((R::R12, 0)), disp: 0 }, R::R8)), [0x46, 0x88, 0x44, 0x23, 0]);
        // mov w [r13 + rax*2 + 8], cx
        assert_eq!(enc(|a| a.store_m(1, Mem { base: R::R13, index: Some((R::Rax, 1)), disp: 8 }, R::Rcx)), [0x66, 0x41, 0x89, 0x4c, 0x45, 8]);
        // mov rax, [rsp+8] (SIB)
        assert_eq!(enc(|a| a.load(3, R::Rax, R::Rsp, 8)), [0x48, 0x8b, 0x44, 0x24, 8]);
        // shl rax, 3
        assert_eq!(enc(|a| a.shift_ri(Sh::Shl, true, R::Rax, 3)), [0x48, 0xc1, 0xe0, 3]);
        // cmovae rax, rcx
        assert_eq!(enc(|a| a.cmov(Cc::Ae, true, R::Rax, R::Rcx)), [0x48, 0x0f, 0x43, 0xc1]);
        // addss xmm1, xmm2 / addsd xmm9, xmm10
        assert_eq!(enc(|a| a.sse_scalar(0x58, false, 1, 2)), [0xf3, 0x0f, 0x58, 0xca]);
        assert_eq!(enc(|a| a.sse_scalar(0x58, true, 9, 10)), [0xf2, 0x45, 0x0f, 0x58, 0xca]);
        // movq rax, xmm3 / movd xmm12, ecx
        assert_eq!(enc(|a| a.movd_from_xmm(true, R::Rax, 3)), [0x66, 0x48, 0x0f, 0x7e, 0xd8]);
        assert_eq!(enc(|a| a.movd_to_xmm(false, 12, R::Rcx)), [0x66, 0x44, 0x0f, 0x6e, 0xe1]);
        // movups xmm8, [r15 + 0x200]
        assert_eq!(enc(|a| a.movups_load(8, Mem::at(R::R15, 0x200))), [0x45, 0x0f, 0x10, 0x87, 0, 2, 0, 0]);
        // insertps xmm2, xmm0, 0x0e
        assert_eq!(enc(|a| a.movss_zero_upper(2, 0)), [0x66, 0x0f, 0x3a, 0x21, 0xd0, 0x0e]);
        // cvttsd2si rax, xmm1
        assert_eq!(enc(|a| a.cvtts2si(true, true, R::Rax, 1)), [0xf2, 0x48, 0x0f, 0x2c, 0xc1]);
        // push r15 / pop r15
        assert_eq!(enc(|a| a.push(R::R15)), [0x41, 0x57]);
        assert_eq!(enc(|a| a.pop(R::R15)), [0x41, 0x5f]);
    }
}
