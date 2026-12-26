//! A64 floating-point semantics on raw bits, for single (`dbl` false) and
//! double precision.
//!
//! The arithmetic itself is IEEE 754 on both architectures; what differs is
//! everything around it, and that is what this module gets right:
//! - NaN operands: A64 returns the first signalling NaN (quieted), else the
//!   first quiet NaN, in operand order (x86 prefers its destination operand).
//! - NaN results of invalid operations: A64's default NaN is positive
//!   (0x7fc00000), x86's is negative.
//! - FMAX/FMIN order -0 below +0; FMAXNM/FMINNM prefer a number to a quiet NaN.
//! - Float-to-integer conversions saturate (x86 returns 0x8000...).
//!
//! FPCR is taken as Android sets it (round to nearest, no flush-to-zero, no
//! default-NaN mode); exception flags in FPSR are not recorded.
//!
//! NaN results of arithmetic (add, sub, mul, div, sqrt) follow x86 by default:
//! the first NaN operand, quieted, else x86's default NaN. That costs nothing
//! in translated code and is what Google's translator does too; only the bits
//! of an already invalid result differ from A64. [`set_exact_nan`] switches
//! to A64's rules (translated code then checks every result).
//! FMAX/FMIN, conversions and comparisons are always A64-exact: there the
//! difference is in values, not only in NaN bits.

use std::cell::Cell;

use crate::decode::{Fp1Op, Fp2Op, Round};

thread_local! {
    static EXACT_NAN: Cell<bool> = const { Cell::new(false) };
}

/// A64 NaN rules for arithmetic results (this thread).
pub fn set_exact_nan(on: bool) {
    EXACT_NAN.with(|e| e.set(on));
}

pub fn exact_nan() -> bool {
    EXACT_NAN.with(|e| e.get())
}

/// x86 rules: the first NaN operand quieted, else x86's (negative) default NaN.
fn x86_nan(ops: &[u64], r: u64, dbl: bool) -> u64 {
    match ops.iter().find(|&&o| is_nan(o, dbl)) {
        Some(&n) => quiet(n, dbl),
        None if is_nan(r, dbl) => {
            if dbl {
                0xfff8_0000_0000_0000
            } else {
                0xffc0_0000
            }
        }
        None => r,
    }
}

#[inline]
pub fn is_nan(a: u64, dbl: bool) -> bool {
    if dbl { f64::from_bits(a).is_nan() } else { f32::from_bits(a as u32).is_nan() }
}

/// Quiet bit clear: signalling NaN.
#[inline]
fn is_snan(a: u64, dbl: bool) -> bool {
    is_nan(a, dbl) && if dbl { a & (1 << 51) == 0 } else { a & (1 << 22) == 0 }
}

#[inline]
fn quiet(a: u64, dbl: bool) -> u64 {
    if dbl { a | 1 << 51 } else { (a | 1 << 22) & 0xffff_ffff }
}

#[inline]
pub fn default_nan(dbl: bool) -> u64 {
    if dbl { 0x7ff8_0000_0000_0000 } else { 0x7fc0_0000 }
}

/// FPProcessNaNs: the NaN result if any operand is a NaN.
pub(crate) fn process_nans(ops: &[u64], dbl: bool) -> Option<u64> {
    if let Some(&s) = ops.iter().find(|&&o| is_snan(o, dbl)) {
        return Some(quiet(s, dbl));
    }
    ops.iter().find(|&&o| is_nan(o, dbl)).copied()
}

/// A computed result: an invalid operation's NaN becomes the default NaN.
#[inline]
fn result(r: u64, dbl: bool) -> u64 {
    if is_nan(r, dbl) { default_nan(dbl) } else { r }
}

#[inline]
fn calc(a: u64, b: u64, dbl: bool, f32op: fn(f32, f32) -> f32, f64op: fn(f64, f64) -> f64) -> u64 {
    let r = if dbl {
        f64op(f64::from_bits(a), f64::from_bits(b)).to_bits()
    } else {
        f32op(f32::from_bits(a as u32), f32::from_bits(b as u32)).to_bits() as u64
    };
    result(r, dbl)
}

#[inline]
fn is_zero(a: u64, dbl: bool) -> bool {
    if dbl { a << 1 == 0 } else { (a as u32) << 1 == 0 }
}

#[inline]
fn negative(a: u64, dbl: bool) -> bool {
    if dbl { a >> 63 == 1 } else { (a >> 31) & 1 == 1 }
}

fn lt(a: u64, b: u64, dbl: bool) -> bool {
    if dbl { f64::from_bits(a) < f64::from_bits(b) } else { f32::from_bits(a as u32) < f32::from_bits(b as u32) }
}

pub fn fp2(op: Fp2Op, a: u64, b: u64, dbl: bool) -> u64 {
    if matches!(op, Fp2Op::MaxNm | Fp2Op::MinNm) {
        // A quiet NaN against a number: the number.
        let (na, nb) = (is_nan(a, dbl) && !is_snan(a, dbl), is_nan(b, dbl) && !is_snan(b, dbl));
        if na && !is_nan(b, dbl) {
            return b;
        }
        if nb && !is_nan(a, dbl) {
            return a;
        }
    }
    if !exact_nan() && matches!(op, Fp2Op::Add | Fp2Op::Sub | Fp2Op::Mul | Fp2Op::Div) {
        let raw = |f32op: fn(f32, f32) -> f32, f64op: fn(f64, f64) -> f64| {
            if dbl {
                f64op(f64::from_bits(a), f64::from_bits(b)).to_bits()
            } else {
                f32op(f32::from_bits(a as u32), f32::from_bits(b as u32)).to_bits() as u64
            }
        };
        let r = match op {
            Fp2Op::Add => raw(|x, y| x + y, |x, y| x + y),
            Fp2Op::Sub => raw(|x, y| x - y, |x, y| x - y),
            Fp2Op::Mul => raw(|x, y| x * y, |x, y| x * y),
            _ => raw(|x, y| x / y, |x, y| x / y),
        };
        return x86_nan(&[a, b], r, dbl);
    }
    if let Some(n) = process_nans(&[a, b], dbl) {
        return n;
    }
    match op {
        Fp2Op::Add => calc(a, b, dbl, |x, y| x + y, |x, y| x + y),
        Fp2Op::Sub => calc(a, b, dbl, |x, y| x - y, |x, y| x - y),
        Fp2Op::Mul => calc(a, b, dbl, |x, y| x * y, |x, y| x * y),
        Fp2Op::Div => calc(a, b, dbl, |x, y| x / y, |x, y| x / y),
        Fp2Op::Nmul => neg(calc(a, b, dbl, |x, y| x * y, |x, y| x * y), dbl),
        Fp2Op::Max | Fp2Op::MaxNm => {
            if is_zero(a, dbl) && is_zero(b, dbl) {
                if negative(a, dbl) { b } else { a }
            } else if lt(a, b, dbl) {
                b
            } else {
                a
            }
        }
        Fp2Op::Min | Fp2Op::MinNm => {
            if is_zero(a, dbl) && is_zero(b, dbl) {
                if negative(a, dbl) { a } else { b }
            } else if lt(b, a, dbl) {
                b
            } else {
                a
            }
        }
    }
}

#[inline]
fn neg(a: u64, dbl: bool) -> u64 {
    if dbl { a ^ 1 << 63 } else { a ^ 1 << 31 }
}

/// Fused multiply-add: (neg_a ? -a : a) + (neg_p ? -(n*m) : n*m).
pub fn fma(a: u64, n: u64, m: u64, neg_a: bool, neg_p: bool, dbl: bool) -> u64 {
    let inf_times_zero = |x: u64, y: u64| {
        let inf = |v: u64| if dbl { f64::from_bits(v).is_infinite() } else { f32::from_bits(v as u32).is_infinite() };
        (inf(x) && is_zero(y, dbl)) || (is_zero(x, dbl) && inf(y))
    };
    // A quiet NaN addend with an invalid product: the default NaN.
    if is_nan(a, dbl) && !is_snan(a, dbl) && inf_times_zero(n, m) {
        return default_nan(dbl);
    }
    if let Some(r) = process_nans(&[a, n, m], dbl) {
        return r;
    }
    let a = if neg_a { neg(a, dbl) } else { a };
    let n = if neg_p { neg(n, dbl) } else { n };
    let r = if dbl {
        f64::from_bits(n).mul_add(f64::from_bits(m), f64::from_bits(a)).to_bits()
    } else {
        f32::from_bits(n as u32).mul_add(f32::from_bits(m as u32), f32::from_bits(a as u32)).to_bits() as u64
    };
    result(r, dbl)
}

fn round_f64(x: f64, round: Round) -> f64 {
    match round {
        Round::Nearest | Round::Current => x.round_ties_even(),
        Round::Up => x.ceil(),
        Round::Down => x.floor(),
        Round::Zero => x.trunc(),
        Round::Away => x.round(),
    }
}

fn round_f32(x: f32, round: Round) -> f32 {
    match round {
        Round::Nearest | Round::Current => x.round_ties_even(),
        Round::Up => x.ceil(),
        Round::Down => x.floor(),
        Round::Zero => x.trunc(),
        Round::Away => x.round(),
    }
}

pub fn fp1(op: Fp1Op, a: u64, dbl: bool) -> u64 {
    match op {
        Fp1Op::Mov => a,
        Fp1Op::Abs => {
            if dbl {
                a & !(1 << 63)
            } else {
                a & 0x7fff_ffff
            }
        }
        Fp1Op::Neg => neg(a, dbl),
        Fp1Op::Sqrt => {
            if !exact_nan() {
                let r = if dbl {
                    f64::from_bits(a).sqrt().to_bits()
                } else {
                    f32::from_bits(a as u32).sqrt().to_bits() as u64
                };
                return x86_nan(&[a], r, dbl);
            }
            if let Some(n) = process_nans(&[a], dbl) {
                return n;
            }
            let r = if dbl {
                f64::from_bits(a).sqrt().to_bits()
            } else {
                f32::from_bits(a as u32).sqrt().to_bits() as u64
            };
            result(r, dbl)
        }
        Fp1Op::Rint(round) => {
            if let Some(n) = process_nans(&[a], dbl) {
                return n;
            }
            if dbl {
                round_f64(f64::from_bits(a), round).to_bits()
            } else {
                round_f32(f32::from_bits(a as u32), round).to_bits() as u64
            }
        }
    }
}

/// FCVT between single and double.
pub fn convert(a: u64, to_dbl: bool) -> u64 {
    if to_dbl {
        let x = f32::from_bits(a as u32);
        if x.is_nan() {
            // Payload kept, quieted.
            let sign = (a >> 31) & 1;
            let frac = (a & 0x7f_ffff) << 29;
            return sign << 63 | 0x7ff8_0000_0000_0000 | frac;
        }
        (x as f64).to_bits()
    } else {
        let x = f64::from_bits(a);
        if x.is_nan() {
            let sign = (a >> 63) & 1;
            let frac = (a >> 29) & 0x7f_ffff;
            return sign << 31 | 0x7fc0_0000 | frac;
        }
        (x as f32).to_bits() as u64
    }
}

/// NZCV of FCMP.
pub fn compare(a: u64, b: u64, dbl: bool) -> u32 {
    if is_nan(a, dbl) || is_nan(b, dbl) {
        return 0b0011 << 28;
    }
    let (x, y) = if dbl {
        (f64::from_bits(a), f64::from_bits(b))
    } else {
        (f32::from_bits(a as u32) as f64, f32::from_bits(b as u32) as f64)
    };
    if x == y {
        0b0110 << 28
    } else if x < y {
        0b1000 << 28
    } else {
        0b0010 << 28
    }
}

/// Float to integer, saturating; NaN gives 0.
pub fn to_int(a: u64, dbl: bool, sf: bool, unsigned: bool, round: Round) -> u64 {
    let x = if dbl { f64::from_bits(a) } else { f32::from_bits(a as u32) as f64 };
    let x = round_f64(x, round);
    match (sf, unsigned) {
        (true, false) => x as i64 as u64,
        (true, true) => x as u64,
        (false, false) => x as i32 as u32 as u64,
        (false, true) => x as u32 as u64,
    }
}

/// Integer to float (round to nearest even).
pub fn from_int(v: u64, sf: bool, unsigned: bool, dbl: bool) -> u64 {
    match (dbl, sf, unsigned) {
        (true, true, false) => (v as i64 as f64).to_bits(),
        (true, true, true) => (v as f64).to_bits(),
        (true, false, false) => (v as i32 as f64).to_bits(),
        (true, false, true) => (v as u32 as f64).to_bits(),
        (false, true, false) => (v as i64 as f32).to_bits() as u64,
        (false, true, true) => (v as f32).to_bits() as u64,
        (false, false, false) => (v as i32 as f32).to_bits() as u64,
        (false, false, true) => (v as u32 as f32).to_bits() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x86_nan_mode() {
        let s = |x: f32| x.to_bits() as u64;
        set_exact_nan(false);
        assert_eq!(fp2(Fp2Op::Sub, s(f32::INFINITY), s(f32::INFINITY), false), 0xffc0_0000);
        assert_eq!(fp2(Fp2Op::Add, 0x7fc0_0001, 0x7f80_0002, false), 0x7fc0_0001);
        // max/min stay A64-exact
        assert_eq!(fp2(Fp2Op::Max, s(-0.0), s(0.0), false), s(0.0));
    }

    #[test]
    fn nans_and_zeros() {
        set_exact_nan(true);
        let s = |x: f32| x.to_bits() as u64;
        // inf - inf: A64's default NaN is positive.
        assert_eq!(fp2(Fp2Op::Sub, s(f32::INFINITY), s(f32::INFINITY), false), 0x7fc0_0000);
        // first quiet NaN wins
        assert_eq!(fp2(Fp2Op::Add, 0x7fc0_0001, 0x7fc0_0002, false), 0x7fc0_0001);
        // a signalling NaN beats an earlier quiet one, quieted
        assert_eq!(fp2(Fp2Op::Add, 0x7fc0_0001, 0x7f80_0002, false), 0x7fc0_0002);
        // max(-0, +0) = +0, min = -0
        assert_eq!(fp2(Fp2Op::Max, s(-0.0), s(0.0), false), s(0.0));
        assert_eq!(fp2(Fp2Op::Min, s(0.0), s(-0.0), false), s(-0.0));
        // maxnm(qNaN, 1) = 1
        assert_eq!(fp2(Fp2Op::MaxNm, 0x7fc0_0000, s(1.0), false), s(1.0));
        assert_eq!(compare(s(1.0), s(2.0), false), 0b1000 << 28);
        assert_eq!(compare(0x7fc0_0000, s(2.0), false), 0b0011 << 28);
    }

    #[test]
    fn conversions_saturate() {
        let d = |x: f64| x.to_bits();
        assert_eq!(to_int(d(1e30), true, false, false, Round::Zero), 0x7fff_ffff);
        assert_eq!(to_int(d(-1e30), true, false, false, Round::Zero), 0x8000_0000);
        assert_eq!(to_int(d(f64::NAN), true, true, false, Round::Zero), 0);
        assert_eq!(to_int(d(-3.5), true, true, false, Round::Away), (-4i64) as u64);
        assert_eq!(to_int(d(2.5), true, true, false, Round::Nearest), 2);
        assert_eq!(to_int(d(-1.0), true, true, true, Round::Zero), 0);
        assert_eq!(f64::from_bits(from_int(u64::MAX, true, true, true)), 18446744073709551616.0);
    }
}
