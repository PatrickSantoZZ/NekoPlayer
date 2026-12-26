//! Advanced SIMD (NEON): decoding and reference execution.
//!
//! Instructions are kept as their raw word ([`Insn::Simd`](crate::decode::Insn));
//! [`classify`] reads the fields once more when they run. Vector registers are
//! handled as 128-bit values with lanes of 8, 16, 32 or 64 bits; a 64-bit
//! (`Q` = 0) result zeroes the upper half, as A64 does. Floating-point lanes
//! use the rules of [`crate::fp`].

use crate::decode::{Fp1Op, Fp2Op, Round};
use crate::fp;
use crate::interp::Cpu;

#[inline]
fn bits(w: u32, hi: u32, lo: u32) -> u32 {
    (w >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

#[inline]
fn bit(w: u32, n: u32) -> bool {
    (w >> n) & 1 != 0
}

/// Instruction groups (see the A64 encoding index, "Data Processing --
/// Scalar Floating-Point and Advanced SIMD" and the structure loads/stores).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    ThreeSame,
    ScalarThreeSame,
    TwoMisc,
    ScalarTwoMisc,
    AcrossLanes,
    Indexed,
    ScalarIndexed,
    ShiftImm,
    ScalarShiftImm,
    ThreeDiff,
    Permute,
    Extract,
    Table,
    ScalarPairwise,
    ScalarCopy,
    OrrBicImm,
    FixedConv,
    LdStMulti,
    LdStSingle,
}

/// The group of `w`, if it is an Advanced SIMD instruction this module runs.
pub fn classify(w: u32) -> Option<Group> {
    let g = if w & 0x9f20_0400 == 0x0e20_0400 && bits(w, 15, 11) != 0b00011 {
        Group::ThreeSame // logic (opcode 00011) is VecLogic
    } else if w & 0xdf20_0400 == 0x5e20_0400 {
        Group::ScalarThreeSame
    } else if w & 0x9f3e_0c00 == 0x0e20_0800 {
        Group::TwoMisc
    } else if w & 0xdf3e_0c00 == 0x5e20_0800 {
        Group::ScalarTwoMisc
    } else if w & 0x9f3e_0c00 == 0x0e30_0800 {
        Group::AcrossLanes
    } else if w & 0xdf3e_0c00 == 0x5e30_0800 {
        Group::ScalarPairwise
    } else if w & 0x9f00_0400 == 0x0f00_0000 {
        Group::Indexed
    } else if w & 0xdf00_0400 == 0x5f00_0000 {
        Group::ScalarIndexed
    } else if w & 0x9f80_0400 == 0x0f00_0400 && bits(w, 22, 19) != 0 {
        Group::ShiftImm
    } else if w & 0xdf80_0400 == 0x5f00_0400 && bits(w, 22, 19) != 0 {
        Group::ScalarShiftImm
    } else if w & 0x9f20_0c00 == 0x0e20_0000 {
        Group::ThreeDiff
    } else if w & 0xbf20_8c00 == 0x0e00_0800 {
        Group::Permute
    } else if w & 0xbfe0_8400 == 0x2e00_0000 {
        Group::Extract
    } else if w & 0xbfe0_9c00 == 0x0e00_0000 {
        Group::Table
    } else if w & 0xffe0_fc00 == 0x5e00_0400 {
        Group::ScalarCopy
    } else if w & 0x9ff8_0400 == 0x0f00_0400 && bits(w, 12, 12) == 1 && bits(w, 15, 12) < 12 {
        Group::OrrBicImm
    } else if w & 0x7f20_0000 == 0x1e00_0000 && bits(w, 23, 22) < 2 {
        Group::FixedConv
    } else if w & 0xbfbf_0000 == 0x0c00_0000 || w & 0xbfa0_0000 == 0x0c80_0000 {
        Group::LdStMulti
    } else if w & 0xbf9f_0000 == 0x0d00_0000 || w & 0xbf80_0000 == 0x0d80_0000 {
        Group::LdStSingle
    } else {
        return None;
    };
    // Rejects encodings inside the group that are not handled, by a dry run
    // on a scratch CPU (no memory is touched for register-only groups).
    if !matches!(g, Group::LdStMulti | Group::LdStSingle) {
        let mut cpu = Cpu::default();
        if !exec_inner(&mut cpu, w, g) {
            return None;
        }
    } else if !ldst_supported(w, g) {
        return None;
    }
    Some(g)
}

// ----- lane helpers -----

#[inline]
fn vq(cpu: &Cpu, r: u32) -> u128 {
    let [lo, hi] = cpu.v[r as usize];
    (hi as u128) << 64 | lo as u128
}

#[inline]
fn set_vq(cpu: &mut Cpu, r: u32, v: u128, q: bool) {
    let v = if q { v } else { v & u64::MAX as u128 };
    cpu.v[r as usize] = [v as u64, (v >> 64) as u64];
}

#[inline]
fn lane(v: u128, esize: u32, i: u32) -> u64 {
    ((v >> (i * esize)) & mask(esize)) as u64
}

#[inline]
fn mask(esize: u32) -> u128 {
    if esize >= 128 { u128::MAX } else { (1u128 << esize) - 1 }
}

#[inline]
fn put(v: &mut u128, esize: u32, i: u32, x: u64) {
    *v = (*v & !(mask(esize) << (i * esize))) | ((x as u128 & mask(esize)) << (i * esize));
}

#[inline]
fn sx(x: u64, esize: u32) -> i64 {
    let s = 64 - esize;
    ((x << s) as i64) >> s
}

/// Lanes in a 64- or 128-bit vector of `esize`-bit elements.
#[inline]
fn lanes(q: bool, esize: u32) -> u32 {
    (if q { 128 } else { 64 }) / esize
}

fn fadd(a: u64, b: u64, d: bool) -> u64 {
    fp::fp2(Fp2Op::Add, a, b, d)
}

fn fsub(a: u64, b: u64, d: bool) -> u64 {
    fp::fp2(Fp2Op::Sub, a, b, d)
}

fn fmul(a: u64, b: u64, d: bool) -> u64 {
    fp::fp2(Fp2Op::Mul, a, b, d)
}

fn fneg(a: u64, d: bool) -> u64 {
    fp::fp1(Fp1Op::Neg, a, d)
}

fn fabs(a: u64, d: bool) -> u64 {
    fp::fp1(Fp1Op::Abs, a, d)
}

fn fcmp_mask(a: u64, b: u64, d: bool, cond: u8) -> u64 {
    let nzcv = fp::compare(a, b, d) >> 28;
    let (n, z, c, v) = (nzcv & 8 != 0, nzcv & 4 != 0, nzcv & 2 != 0, nzcv & 1 != 0);
    let unordered = c && v;
    let r = match cond {
        0 => z && !unordered,            // eq
        1 => !unordered && (n == v),     // ge (ordered >=)
        2 => !unordered && !z && n == v, // gt
        3 => !unordered && (z || n != v), // le
        _ => !unordered && n != v,        // lt
    };
    if r { if d { u64::MAX } else { 0xffff_ffff } } else { 0 }
}

/// FRECPS: 2 - a*b; FRSQRTS: (3 - a*b) / 2 (fused, A64 special cases for inf*0).
fn frecps(a: u64, b: u64, d: bool, rsqrt: bool) -> u64 {
    let inf_zero = |x: u64, y: u64| {
        let isinf = |v: u64| if d { f64::from_bits(v).is_infinite() } else { f32::from_bits(v as u32).is_infinite() };
        let iszero = |v: u64| if d { f64::from_bits(v) == 0.0 } else { f32::from_bits(v as u32) == 0.0 };
        (isinf(x) && iszero(y)) || (iszero(x) && isinf(y))
    };
    if fp::is_nan(a, d) || fp::is_nan(b, d) {
        return fp::fp2(Fp2Op::Add, a, b, d); // NaN propagation
    }
    if inf_zero(a, b) {
        return if d {
            (if rsqrt { 1.5f64 } else { 2.0 }).to_bits()
        } else {
            (if rsqrt { 1.5f32 } else { 2.0 }).to_bits() as u64
        };
    }
    if d {
        let (x, y) = (f64::from_bits(a), f64::from_bits(b));
        let r = if rsqrt { (-x).mul_add(y, 3.0) / 2.0 } else { (-x).mul_add(y, 2.0) };
        r.to_bits()
    } else {
        let (x, y) = (f32::from_bits(a as u32), f32::from_bits(b as u32));
        let r = if rsqrt { (-x).mul_add(y, 3.0) / 2.0 } else { (-x).mul_add(y, 2.0) };
        r.to_bits() as u64
    }
}

/// FRECPE / FRSQRTE: the A64 estimate algorithms (FPRecipEstimate and
/// FPRSqrtEstimate without FEAT_RPRES; FPCR.FZ clear, round to nearest).
fn festimate(a: u64, d: bool, rsqrt: bool) -> u64 {
    if let Some(n) = fp::process_nans(&[a], d) {
        return n;
    }
    let (sign_bit, exp_bits, frac_bits) = if d { (63, 11, 52) } else { (31, 8, 23) };
    let sign = (a >> sign_bit) & 1;
    let mut exp = ((a >> frac_bits) & ((1 << exp_bits) - 1)) as i64;
    let max_exp = (1i64 << exp_bits) - 1;
    // 52-bit fraction, as the pseudocode widens singles.
    let mut fraction = (a & ((1u64 << frac_bits) - 1)) << (52 - frac_bits);
    let inf = (max_exp as u64) << frac_bits;
    if exp == max_exp {
        // Infinity (NaNs are handled above).
        return if rsqrt {
            if sign == 1 { fp::default_nan(d) } else { 0 }
        } else {
            sign << sign_bit
        };
    }
    if exp == 0 && fraction == 0 {
        return sign << sign_bit | inf;
    }
    if rsqrt {
        if sign == 1 {
            return fp::default_nan(d);
        }
        if exp == 0 {
            while fraction & (1 << 51) == 0 {
                fraction <<= 1;
                exp -= 1;
            }
            fraction = (fraction << 1) & ((1 << 52) - 1);
        }
        let scaled = if exp & 1 == 0 { 0x100 | (fraction >> 44) } else { 0x80 | (fraction >> 45) };
        let result_exp = if d { (3068 - exp).div_euclid(2) } else { (380 - exp).div_euclid(2) };
        let est = rsqrt_estimate(scaled) & 0xff;
        return (result_exp as u64) << frac_bits | est << (frac_bits - 8);
    }
    // Reciprocal: below 2^-128 (single) or 2^-1024 (double) it overflows
    // to infinity; in the widened fraction both are "under bit 50".
    if exp == 0 && fraction < 1 << 50 {
        return sign << sign_bit | inf;
    }
    if exp == 0 {
        if fraction & (1 << 51) == 0 {
            exp = -1;
            fraction = (fraction << 2) & ((1 << 52) - 1);
        } else {
            fraction = (fraction << 1) & ((1 << 52) - 1);
        }
    }
    let scaled = 0x100 | (fraction >> 44);
    let mut result_exp = if d { 2045 - exp } else { 253 - exp };
    let est = recip_estimate(scaled) & 0xff;
    let mut fraction = est << 44;
    if result_exp == 0 {
        fraction = 1 << 51 | fraction >> 1;
    } else if result_exp == -1 {
        fraction = 1 << 50 | fraction >> 2;
        result_exp = 0;
    }
    sign << sign_bit | (result_exp as u64) << frac_bits | fraction >> (52 - frac_bits)
}

/// RecipEstimate: 9-bit input in [256, 512), result in [256, 512).
pub(crate) const fn recip_estimate(a: u64) -> u64 {
    let a = a * 2 + 1;
    let b = (1 << 19) / a;
    (b + 1) / 2
}

/// RecipSqrtEstimate: 9-bit input in [128, 512), result in [256, 512).
pub(crate) const fn rsqrt_estimate(a: u64) -> u64 {
    let a = if a < 256 { a * 2 + 1 } else { ((a >> 1 << 1) + 1) * 2 };
    let mut b = 512u64;
    while a * (b + 1) * (b + 1) < 1 << 28 {
        b += 1;
    }
    (b + 1) / 2
}

/// IEEE half precision to single (exact).
fn f16_to_f32(h: u64) -> u64 {
    let h = h as u32 & 0xffff;
    let sign = (h >> 15) << 31;
    let exp = (h >> 10) & 0x1f;
    let frac = h & 0x3ff;
    let bits = match exp {
        0 if frac == 0 => sign,
        0 => {
            // subnormal: normalize
            let mut e = 127 - 15 + 1;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            sign | (e as u32) << 23 | (f & 0x3ff) << 13
        }
        0x1f => sign | 0x7f80_0000 | frac << 13 | if frac != 0 { 1 << 22 } else { 0 },
        _ => sign | (exp + 127 - 15) << 23 | frac << 13,
    };
    bits as u64
}

/// Single to IEEE half precision, rounding to nearest even.
fn f32_to_f16(x: u64) -> u64 {
    let x = x as u32;
    let sign = (x >> 16) & 0x8000;
    let exp = ((x >> 23) & 0xff) as i32;
    let frac = x & 0x7f_ffff;
    if exp == 0xff {
        return (sign | 0x7c00 | if frac != 0 { 0x200 | (frac >> 13) } else { 0 }) as u64;
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return (sign | 0x7c00) as u64; // overflow: infinity
    }
    let (mant, shift) = if e <= 0 {
        if e < -10 {
            return sign as u64;
        }
        ((frac | 0x80_0000), (14 - e) as u32)
    } else {
        (frac, 13u32)
    };
    let mut r = mant >> shift;
    let rem = mant & ((1 << shift) - 1);
    let half = 1 << (shift - 1);
    if rem > half || (rem == half && r & 1 == 1) {
        r += 1;
    }
    let out = if e <= 0 { r } else { ((e as u32) << 10) + r };
    (sign | out) as u64
}

// ----- execution -----

/// Runs an Advanced SIMD instruction; false if it is not supported.
pub fn exec(cpu: &mut Cpu, w: u32) -> bool {
    match classify(w) {
        Some(g @ (Group::LdStMulti | Group::LdStSingle)) => ldst(cpu, w, g),
        Some(g) => exec_inner(cpu, w, g),
        None => false,
    }
}

fn exec_inner(cpu: &mut Cpu, w: u32, g: Group) -> bool {
    let (rd, rn, rm) = (bits(w, 4, 0), bits(w, 9, 5), bits(w, 20, 16));
    let q = bit(w, 30);
    let u = bit(w, 29);
    let size = bits(w, 23, 22);
    match g {
        Group::ThreeSame | Group::ScalarThreeSame => {
            let scalar = g == Group::ScalarThreeSame;
            let opcode = bits(w, 15, 11);
            let (a, b, d0) = (vq(cpu, rn), vq(cpu, rm), vq(cpu, rd));
            let mut r = 0u128;
            if opcode >= 0b11000 {
                // floating point: size<0> = double, size<1> selects a second op set
                let dbl = size & 1 == 1;
                let es = if dbl { 64 } else { 32 };
                let n = if scalar { 1 } else { lanes(q, es) };
                if !q && dbl && !scalar {
                    return false;
                }
                let hi = size >> 1;
                // faddp (U1 hi0 11010), fmax(nm)p / fmin(nm)p (U1 11110 / 11000)
                let pairwise = !scalar && u && ((opcode == 0b11010 && hi == 0) || opcode == 0b11000 || opcode == 0b11110);
                for i in 0..n {
                    let (x, y) = if pairwise {
                        let src = |k: u32| if k < n { lane(a, es, k) } else { lane(b, es, k - n) };
                        (src(2 * i), src(2 * i + 1))
                    } else {
                        (lane(a, es, i), lane(b, es, i))
                    };
                    let acc = lane(d0, es, i);
                    let v = match (u, hi, opcode) {
                        (false, 0, 0b11010) => fadd(x, y, dbl),
                        (false, 1, 0b11010) => fsub(x, y, dbl),
                        (true, 0, 0b11010) => fadd(x, y, dbl), // faddp (pairs above)
                        (true, 1, 0b11010) => fabs(fsub(x, y, dbl), dbl), // fabd
                        (true, 0, 0b11011) => fmul(x, y, dbl),
                        (false, 0, 0b11011) => fmul(x, y, dbl), // fmulx (no 0*inf special case)
                        (true, 0, 0b11111) => fp::fp2(Fp2Op::Div, x, y, dbl),
                        (false, 0, 0b11001) => fadd(acc, fmul(x, y, dbl), dbl), // fmla (fused below)
                        (false, 1, 0b11001) => fsub(acc, fmul(x, y, dbl), dbl), // fmls
                        (false, 0, 0b11110) => fp::fp2(Fp2Op::Max, x, y, dbl),
                        (false, 1, 0b11110) => fp::fp2(Fp2Op::Min, x, y, dbl),
                        (true, 0, 0b11110) => fp::fp2(Fp2Op::Max, x, y, dbl), // fmaxp
                        (true, 1, 0b11110) => fp::fp2(Fp2Op::Min, x, y, dbl), // fminp
                        (false, 0, 0b11000) => fp::fp2(Fp2Op::MaxNm, x, y, dbl),
                        (false, 1, 0b11000) => fp::fp2(Fp2Op::MinNm, x, y, dbl),
                        (true, 0, 0b11000) => fp::fp2(Fp2Op::MaxNm, x, y, dbl), // fmaxnmp
                        (true, 1, 0b11000) => fp::fp2(Fp2Op::MinNm, x, y, dbl), // fminnmp
                        (false, 0, 0b11100) => fcmp_mask(x, y, dbl, 0), // fcmeq
                        (true, 0, 0b11100) => fcmp_mask(x, y, dbl, 1),  // fcmge
                        (true, 1, 0b11100) => fcmp_mask(x, y, dbl, 2),  // fcmgt
                        (true, 0, 0b11101) => fcmp_mask(fabs(x, dbl), fabs(y, dbl), dbl, 1), // facge
                        (true, 1, 0b11101) => fcmp_mask(fabs(x, dbl), fabs(y, dbl), dbl, 2), // facgt
                        (false, 0, 0b11111) => frecps(x, y, dbl, false),
                        (false, 1, 0b11111) => frecps(x, y, dbl, true),
                        _ => return false,
                    };
                    // FMLA / FMLS are fused in A64.
                    let v = match (u, hi, opcode) {
                        (false, 0, 0b11001) | (false, 1, 0b11001) => fp::fma(acc, x, y, false, hi == 1, dbl),
                        _ => v,
                    };
                    put(&mut r, es, i, v);
                }
                if scalar {
                    cpu.v[rd as usize] = [lane(r, es, 0), 0];
                } else {
                    set_vq(cpu, rd, r, q);
                }
                return true;
            }
            let es = 8 << size;
            if scalar && size != 3 && !matches!(opcode, 0b00001 | 0b00101 | 0b01001 | 0b01011 | 0b10110) {
                return false; // scalar integer three-same: mostly 64-bit only
            }
            let n = if scalar { 1 } else { lanes(q, es) };
            if !q && es == 64 && !scalar {
                return false;
            }
            for i in 0..n {
                let pair = |k: u32| if k < n { lane(a, es, k) } else { lane(b, es, k - n) };
                let (x, y) = (lane(a, es, i), lane(b, es, i));
                let acc = lane(d0, es, i);
                let m = mask(es) as u64;
                let all = |c: bool| if c { m } else { 0 };
                let v = match (u, opcode) {
                    (false, 0b10000) => x.wrapping_add(y),
                    (true, 0b10000) => x.wrapping_sub(y),
                    (false, 0b10011) => x.wrapping_mul(y),
                    (false, 0b10010) => acc.wrapping_add(x.wrapping_mul(y)), // mla
                    (true, 0b10010) => acc.wrapping_sub(x.wrapping_mul(y)),  // mls
                    (true, 0b10001) => all(x == y),                          // cmeq
                    (false, 0b10001) => all(x & y != 0),                     // cmtst
                    (false, 0b00110) => all(sx(x, es) > sx(y, es)),          // cmgt
                    (false, 0b00111) => all(sx(x, es) >= sx(y, es)),         // cmge
                    (true, 0b00110) => all(x > y),                           // cmhi
                    (true, 0b00111) => all(x >= y),                          // cmhs
                    (false, 0b01100) => if sx(x, es) > sx(y, es) { x } else { y }, // smax
                    (true, 0b01100) => x.max(y),
                    (false, 0b01101) => if sx(x, es) < sx(y, es) { x } else { y }, // smin
                    (true, 0b01101) => x.min(y),
                    (false, 0b10111) => pair(2 * i).wrapping_add(pair(2 * i + 1)), // addp
                    (false, 0b10100) => {
                        let (p, q2) = (pair(2 * i), pair(2 * i + 1));
                        if sx(p, es) > sx(q2, es) { p } else { q2 } // smaxp
                    }
                    (true, 0b10100) => pair(2 * i).max(pair(2 * i + 1)), // umaxp
                    (false, 0b10101) => {
                        let (p, q2) = (pair(2 * i), pair(2 * i + 1));
                        if sx(p, es) < sx(q2, es) { p } else { q2 } // sminp
                    }
                    (true, 0b10101) => pair(2 * i).min(pair(2 * i + 1)), // uminp
                    (_, 0b01000) => {
                        // sshl / ushl: shift by the signed low byte of y
                        let s = y as u8 as i8 as i32;
                        if s >= 0 {
                            if s >= es as i32 { 0 } else { x << s }
                        } else if u {
                            if -s >= es as i32 { 0 } else { x >> -s }
                        } else {
                            let sh = (-s).min(es as i32 - 1);
                            (sx(x, es) >> sh) as u64
                        }
                    }
                    (false, 0b01110) => sx(x, es).abs_diff(sx(y, es)),                        // sabd
                    (true, 0b01110) => x.abs_diff(y),                                         // uabd
                    (false, 0b01111) => acc.wrapping_add(sx(x, es).abs_diff(sx(y, es))),      // saba
                    (true, 0b01111) => acc.wrapping_add(x.abs_diff(y)),                       // uaba
                    (false, 0b00100) => (((sx(x, es) as i128 - sx(y, es) as i128) >> 1) as i64) as u64, // shsub
                    (true, 0b00100) => (((x as i128 - y as i128) >> 1) as i64) as u64,                   // uhsub
                    (false, 0b10110) if es == 16 || es == 32 => {
                        // sqdmulh
                        let p = 2 * (sx(x, es) as i128) * (sx(y, es) as i128);
                        ((p >> es).clamp(-(1i128 << (es - 1)), (1i128 << (es - 1)) - 1)) as i64 as u64
                    }
                    (false, 0b00000) => (((sx(x, es) as i128 + sx(y, es) as i128) >> 1) as i64) as u64, // shadd
                    (true, 0b00000) => ((x as u128 + y as u128) >> 1) as u64,                           // uhadd
                    (true, 0b00010) => ((x as u128 + y as u128 + 1) >> 1) as u64,                       // urhadd
                    (false, 0b00001) | (true, 0b00001) | (false, 0b00101) | (true, 0b00101) => {
                        // sqadd / uqadd / sqsub / uqsub
                        let add = opcode == 0b00001;
                        if u {
                            let (xx, yy) = (x as u128, y as u128);
                            if add { (xx + yy).min(m as u128) as u64 } else { xx.saturating_sub(yy) as u64 }
                        } else {
                            let (lo, hi) = (-(1i128 << (es - 1)), (1i128 << (es - 1)) - 1);
                            let r = if add { sx(x, es) as i128 + sx(y, es) as i128 } else { sx(x, es) as i128 - sx(y, es) as i128 };
                            r.clamp(lo, hi) as i64 as u64
                        }
                    }
                    _ => return false,
                };
                put(&mut r, es, i, v);
            }
            if scalar {
                cpu.v[rd as usize] = [lane(r, es, 0), 0];
            } else {
                set_vq(cpu, rd, r, q);
            }
            true
        }
        Group::TwoMisc | Group::ScalarTwoMisc => {
            let scalar = g == Group::ScalarTwoMisc;
            let opcode = bits(w, 16, 12);
            let a = vq(cpu, rn);
            let d0 = vq(cpu, rd);
            let mut r = 0u128;
            // Floating-point forms: opcodes 011xx and 11xxx (10xxx are the
            // narrowing/widening forms handled first).
            if u && opcode == 0b10011 {
                // shll / shll2: widen, shift left by the element size
                if size == 3 {
                    return false;
                }
                let es = 8 << size;
                let src = if q { a >> 64 } else { a };
                let mut v = 0u128;
                for i in 0..(64 / es) {
                    put(&mut v, 2 * es, i, lane(src, es, i) << es);
                }
                set_vq(cpu, rd, v, true);
                return true;
            }
            let narrow = matches!((u, opcode), (false, 0b10010) | (false, 0b10100) | (true, 0b10100) | (true, 0b10010) | (false, 0b10110) | (true, 0b10110));
            if narrow {
                // xtn / sqxtn / uqxtn / sqxtun; fcvtn (opcode 10110, u=0); fcvtxn
                let part = q; // the "2" forms write the upper half
                if opcode == 0b10110 {
                    if u {
                        return false; // fcvtxn
                    }
                    // fcvtn: 4s -> 4h (size 0) or 2d -> 2s (size 1)
                    let mut v = if part { d0 & u64::MAX as u128 } else { 0 };
                    if size & 1 == 0 {
                        for i in 0..4 {
                            put(&mut v, 16, i + if part { 4 } else { 0 }, f32_to_f16(lane(a, 32, i)));
                        }
                    } else {
                        for i in 0..2 {
                            put(&mut v, 32, i + if part { 2 } else { 0 }, fp::convert(lane(a, 64, i), false));
                        }
                    }
                    set_vq(cpu, rd, v, true);
                    return true;
                }
                if size == 3 {
                    return false;
                }
                let es = 8 << size; // destination element
                let mut v = if part { d0 & u64::MAX as u128 } else { 0 };
                for i in 0..(64 / es) {
                    let x = lane(a, 2 * es, i);
                    let m = mask(es) as u64;
                    let y = match (u, opcode) {
                        (false, 0b10010) => x & m, // xtn
                        (false, 0b10100) => (sx(x, 2 * es).clamp(-(1 << (es - 1)), (1 << (es - 1)) - 1) as u64) & m, // sqxtn
                        (true, 0b10100) => x.min(m),                                                                 // uqxtn
                        (true, 0b10010) => (sx(x, 2 * es).clamp(0, m as i64) as u64) & m,                            // sqxtun
                        _ => return false,
                    };
                    put(&mut v, es, i + if part { 64 / es } else { 0 }, y);
                }
                set_vq(cpu, rd, v, true);
                return true;
            }
            if opcode == 0b10111 && !u {
                // fcvtl / fcvtl2: 4h -> 4s (size 0) or 2s -> 2d (size 1)
                let src = if q { a >> 64 } else { a };
                let mut v = 0u128;
                if size & 1 == 0 {
                    for i in 0..4 {
                        put(&mut v, 32, i, f16_to_f32(lane(src, 16, i)));
                    }
                } else {
                    for i in 0..2 {
                        put(&mut v, 64, i, fp::convert(lane(src, 32, i), true));
                    }
                }
                set_vq(cpu, rd, v, true);
                return true;
            }
            if opcode >= 0b01100 && !(0b10000..=0b10111).contains(&opcode) {
                let dbl = size & 1 == 1;
                let es = if dbl { 64 } else { 32 };
                if !q && dbl && !scalar {
                    return false;
                }
                let n = if scalar { 1 } else { lanes(q, es) };
                let hi = size >> 1;
                for i in 0..n {
                    let x = lane(a, es, i);
                    let zero = 0u64;
                    let v = match (u, hi, opcode) {
                        (false, 1, 0b01111) => fabs(x, dbl),
                        (true, 1, 0b01111) => fneg(x, dbl),
                        (true, 1, 0b11111) => fp::fp1(Fp1Op::Sqrt, x, dbl),
                        (false, 1, 0b01100) => fcmp_mask(x, zero, dbl, 2), // fcmgt #0
                        (false, 1, 0b01101) => fcmp_mask(x, zero, dbl, 0), // fcmeq #0
                        (false, 1, 0b01110) => fcmp_mask(x, zero, dbl, 4), // fcmlt #0
                        (true, 1, 0b01100) => fcmp_mask(x, zero, dbl, 1),  // fcmge #0
                        (true, 1, 0b01101) => fcmp_mask(x, zero, dbl, 3),  // fcmle #0
                        (false, 1, 0b11101) => festimate(x, dbl, false),   // frecpe
                        (true, 1, 0b11101) => festimate(x, dbl, true),     // frsqrte
                        (false, 0, 0b11101) => fp::from_int(x, dbl, false, dbl), // scvtf
                        (true, 0, 0b11101) => fp::from_int(x, dbl, true, dbl),   // ucvtf
                        (false, 1, 0b11011) => fp::to_int(x, dbl, dbl, false, Round::Zero), // fcvtzs
                        (true, 1, 0b11011) => fp::to_int(x, dbl, dbl, true, Round::Zero),   // fcvtzu
                        (false, 0, 0b11010) => fp::to_int(x, dbl, dbl, false, Round::Nearest), // fcvtns
                        (true, 0, 0b11010) => fp::to_int(x, dbl, dbl, true, Round::Nearest),
                        (false, 0, 0b11011) => fp::to_int(x, dbl, dbl, false, Round::Down), // fcvtms
                        (true, 0, 0b11011) => fp::to_int(x, dbl, dbl, true, Round::Down),
                        (false, 1, 0b11010) => fp::to_int(x, dbl, dbl, false, Round::Up), // fcvtps
                        (true, 1, 0b11010) => fp::to_int(x, dbl, dbl, true, Round::Up),
                        (false, 0, 0b11100) => fp::to_int(x, dbl, dbl, false, Round::Away), // fcvtas
                        (true, 0, 0b11100) => fp::to_int(x, dbl, dbl, true, Round::Away),
                        (false, 0, 0b11000) => fp::fp1(Fp1Op::Rint(Round::Nearest), x, dbl), // frintn
                        (false, 1, 0b11000) => fp::fp1(Fp1Op::Rint(Round::Up), x, dbl),      // frintp
                        (false, 0, 0b11001) => fp::fp1(Fp1Op::Rint(Round::Down), x, dbl),    // frintm
                        (false, 1, 0b11001) => fp::fp1(Fp1Op::Rint(Round::Zero), x, dbl),    // frintz
                        (true, 0, 0b11000) => fp::fp1(Fp1Op::Rint(Round::Away), x, dbl),     // frinta
                        (true, 0, 0b11001) => fp::fp1(Fp1Op::Rint(Round::Current), x, dbl),  // frintx
                        (true, 1, 0b11001) => fp::fp1(Fp1Op::Rint(Round::Current), x, dbl),  // frinti
                        _ => return false,
                    };
                    let v = if !dbl { v & 0xffff_ffff } else { v };
                    put(&mut r, es, i, v);
                }
                if scalar {
                    cpu.v[rd as usize] = [lane(r, es, 0), 0];
                } else {
                    set_vq(cpu, rd, r, q);
                }
                return true;
            }
            // Integer forms. CNT / NOT / RBIT always work on bytes (size
            // selects the operation there).
            let es = if opcode == 0b00101 { 8 } else { 8 << size };
            if scalar && size != 3 {
                return false;
            }
            if !q && es == 64 && !scalar {
                return false;
            }
            let n = if scalar { 1 } else { lanes(q, es) };
            let m = mask(es) as u64;
            for i in 0..n {
                let x = lane(a, es, i);
                let all = |c: bool| if c { m } else { 0 };
                let v = match (u, opcode) {
                    (false, 0b00000) => {
                        // rev64: reverse elements within 64-bit halves
                        let per = 64 / es;
                        lane(a, es, (i / per) * per + (per - 1 - i % per))
                    }
                    (true, 0b00000) => {
                        if es > 16 {
                            return false;
                        }
                        let per = 32 / es; // rev32
                        lane(a, es, (i / per) * per + (per - 1 - i % per))
                    }
                    (false, 0b00001) => {
                        if es != 8 {
                            return false;
                        }
                        let per = 2; // rev16
                        lane(a, es, (i / per) * per + (per - 1 - i % per))
                    }
                    (false, 0b00101) if size == 0 => (x as u8).count_ones() as u64,     // cnt
                    (true, 0b00101) if size == 0 => !x & m,                               // not / mvn
                    (true, 0b00101) if size == 1 => (x as u8).reverse_bits() as u64,     // rbit
                    (true, 0b00100) => (x << (64 - es)).leading_zeros().min(es) as u64, // clz
                    (true, 0b01011) => x.wrapping_neg() & m,                            // neg
                    (false, 0b01011) => (sx(x, es).wrapping_abs() as u64) & m,          // abs
                    (false, 0b01001) => all(x == 0),                                    // cmeq #0
                    (false, 0b01000) => all(sx(x, es) > 0),                             // cmgt #0
                    (true, 0b01000) => all(sx(x, es) >= 0),                             // cmge #0
                    (true, 0b01001) => all(sx(x, es) <= 0),                             // cmle #0
                    (false, 0b01010) => all(sx(x, es) < 0),                             // cmlt #0
                    (false, 0b00010) | (true, 0b00010) | (false, 0b00110) | (true, 0b00110) => {
                        // saddlp / uaddlp / sadalp / uadalp: pairwise widening add
                        if i >= n / 2 {
                            break;
                        }
                        let (p0, p1) = (lane(a, es, 2 * i), lane(a, es, 2 * i + 1));
                        let s = if u { p0 + p1 } else { (sx(p0, es) + sx(p1, es)) as u64 };
                        let acc = if opcode == 0b00110 { lane(d0, 2 * es, i) } else { 0 };
                        put(&mut r, 2 * es, i, acc.wrapping_add(s));
                        continue;
                    }
                    _ => return false,
                };
                put(&mut r, es, i, v);
            }
            if scalar {
                cpu.v[rd as usize] = [lane(r, es, 0), 0];
            } else {
                set_vq(cpu, rd, r, q);
            }
            true
        }
        Group::AcrossLanes => {
            let opcode = bits(w, 16, 12);
            let a = vq(cpu, rn);
            if opcode == 0b01100 || opcode == 0b01111 {
                // fmaxnmv / fminnmv (size<1>) and fmaxv / fminv: 4s only
                if !q || size & 1 == 1 || !u {
                    return false;
                }
                let op = match (opcode, size >> 1) {
                    (0b01100, 0) => Fp2Op::MaxNm,
                    (0b01100, _) => Fp2Op::MinNm,
                    (0b01111, 0) => Fp2Op::Max,
                    _ => Fp2Op::Min,
                };
                let l = |i| lane(a, 32, i);
                let r = fp::fp2(op, fp::fp2(op, l(0), l(1), false), fp::fp2(op, l(2), l(3), false), false);
                cpu.v[rd as usize] = [r, 0];
                return true;
            }
            let es = 8 << size;
            if es == 64 || (!q && es == 32) {
                return false;
            }
            let n = lanes(q, es);
            let vals: Vec<u64> = (0..n).map(|i| lane(a, es, i)).collect();
            let r = match (u, opcode) {
                (false, 0b11011) => vals.iter().fold(0u64, |s, &x| s.wrapping_add(x)) & mask(es) as u64, // addv
                (false, 0b00011) => vals.iter().fold(0i64, |s, &x| s + sx(x, es)) as u64 & mask(2 * es) as u64, // saddlv
                (true, 0b00011) => vals.iter().sum::<u64>() & mask(2 * es) as u64, // uaddlv
                (false, 0b01010) => *vals.iter().max_by_key(|&&x| sx(x, es)).unwrap(), // smaxv
                (true, 0b01010) => *vals.iter().max().unwrap(),                        // umaxv
                (false, 0b11010) => *vals.iter().min_by_key(|&&x| sx(x, es)).unwrap(), // sminv
                (true, 0b11010) => *vals.iter().min().unwrap(),                        // uminv
                _ => return false,
            };
            cpu.v[rd as usize] = [r, 0];
            true
        }
        Group::ScalarPairwise => {
            let opcode = bits(w, 16, 12);
            let a = vq(cpu, rn);
            let r = match (u, opcode) {
                (false, 0b11011) if size == 3 => lane(a, 64, 0).wrapping_add(lane(a, 64, 1)), // addp d
                (true, 0b01101) => {
                    let dbl = size & 1 == 1;
                    let es = if dbl { 64 } else { 32 };
                    if size >> 1 != 0 {
                        return false;
                    }
                    fadd(lane(a, es, 0), lane(a, es, 1), dbl) // faddp scalar
                }
                (true, 0b01111) | (true, 0b01100) => {
                    let dbl = size & 1 == 1;
                    let es = if dbl { 64 } else { 32 };
                    let op = match (opcode, size >> 1) {
                        (0b01111, 0) => Fp2Op::Max,
                        (0b01111, _) => Fp2Op::Min,
                        (_, 0) => Fp2Op::MaxNm,
                        _ => Fp2Op::MinNm,
                    };
                    fp::fp2(op, lane(a, es, 0), lane(a, es, 1), dbl)
                }
                _ => return false,
            };
            cpu.v[rd as usize] = [r, 0];
            true
        }
        Group::Indexed | Group::ScalarIndexed => {
            let scalar = g == Group::ScalarIndexed;
            let opcode = bits(w, 15, 12);
            let (l, m_hi, h) = (bits(w, 21, 21), bits(w, 20, 20), bits(w, 11, 11));
            let fp_op = matches!(opcode, 0b0001 | 0b0101 | 0b1001) && !(u && opcode != 0b1001);
            // Element index and register: H:L (32-bit), H (64-bit, L = 0),
            // H:L:M with a 4-bit register (16-bit integer).
            let (es, index) = if fp_op {
                match size {
                    2 => (32, (h << 1) | l),
                    3 if l == 0 => (64, h),
                    _ => return false,
                }
            } else {
                match size {
                    1 => (16, (h << 2) | (l << 1) | m_hi),
                    2 => (32, (h << 1) | l),
                    _ => return false,
                }
            };
            let rm_full = if es == 16 { rm & 0xf } else { rm };
            let elem = lane(vq(cpu, rm_full), es, index);
            let (a, d0) = (vq(cpu, rn), vq(cpu, rd));
            let n = if scalar { 1 } else { lanes(q, es) };
            if !q && es == 64 && !scalar {
                return false;
            }
            let dbl = es == 64;
            let mut r = 0u128;
            for i in 0..n {
                let (x, acc) = (lane(a, es, i), lane(d0, es, i));
                let v = match (u, opcode, fp_op) {
                    (false, 0b1001, true) => fmul(x, elem, dbl),                       // fmul (element)
                    (true, 0b1001, true) => fmul(x, elem, dbl),                        // fmulx (element)
                    (false, 0b0001, true) => fp::fma(acc, x, elem, false, false, dbl), // fmla (element)
                    (false, 0b0101, true) => fp::fma(acc, x, elem, false, true, dbl),  // fmls (element)
                    (false, 0b1000, false) => x.wrapping_mul(elem),                    // mul (element)
                    (true, 0b0000, false) => acc.wrapping_add(x.wrapping_mul(elem)),   // mla (element)
                    (true, 0b0100, false) => acc.wrapping_sub(x.wrapping_mul(elem)),   // mls (element)
                    _ => return false,
                };
                put(&mut r, es, i, v);
            }
            if scalar {
                cpu.v[rd as usize] = [lane(r, es, 0), 0];
            } else {
                set_vq(cpu, rd, r, q);
            }
            true
        }
        Group::ShiftImm | Group::ScalarShiftImm => {
            let scalar = g == Group::ScalarShiftImm;
            let immh = bits(w, 22, 19);
            let immhb = bits(w, 22, 16);
            let opcode = bits(w, 15, 11);
            // Element size from the highest set bit of immh.
            let es = match immh {
                1 => 8,
                2..=3 => 16,
                4..=7 => 32,
                _ => 64,
            } as u32;
            let (a, d0) = (vq(cpu, rn), vq(cpu, rd));
            let mut r = 0u128;
            // Widening (sshll/ushll) and narrowing (shrn) use the smaller size.
            match (u, opcode) {
                (_, 0b10100) => {
                    // sshll / ushll (also sxtl / uxtl)
                    if immh >= 8 {
                        return false;
                    }
                    let sh = immhb - es; // es: the source element size
                    let src = if q { a >> 64 } else { a };
                    for i in 0..(64 / es) {
                        let x = lane(src, es, i);
                        let x = if u { x } else { sx(x, es) as u64 };
                        put(&mut r, 2 * es, i, x << sh);
                    }
                    set_vq(cpu, rd, r, true);
                    return true;
                }
                (false, 0b10000) | (false, 0b10001) => {
                    // shrn / rshrn
                    if immh >= 8 {
                        return false;
                    }
                    let sh = 2 * es - immhb;
                    let mut v = if q { d0 & u64::MAX as u128 } else { 0 };
                    for i in 0..(64 / es) {
                        let x = lane(a, 2 * es, i) as u128;
                        let x = if opcode == 0b10001 { (x + (1u128 << (sh - 1))) >> sh } else { x >> sh };
                        put(&mut v, es, i + if q { 64 / es } else { 0 }, x as u64);
                    }
                    set_vq(cpu, rd, v, true);
                    return true;
                }
                (true, 0b10000) | (true, 0b10001) => {
                    // sqshrun / sqrshrun: signed to unsigned, saturating narrow
                    if immh >= 8 {
                        return false;
                    }
                    let sh = 2 * es - immhb;
                    let mut v = if q { d0 & u64::MAX as u128 } else { 0 };
                    for i in 0..(64 / es) {
                        let x = sx(lane(a, 2 * es, i), 2 * es) as i128;
                        let x = if opcode == 0b10001 { (x + (1i128 << (sh - 1))) >> sh } else { x >> sh };
                        put(&mut v, es, i + if q { 64 / es } else { 0 }, x.clamp(0, mask(es) as i128) as u64);
                    }
                    set_vq(cpu, rd, v, true);
                    return true;
                }
                (_, 0b11100) => {
                    // scvtf / ucvtf (fixed point, vector)
                    if es < 32 {
                        return false;
                    }
                    let fbits = 2 * es - immhb;
                    let dbl = es == 64;
                    let n = if scalar { 1 } else { lanes(q, es) };
                    for i in 0..n {
                        let x = lane(a, es, i);
                        let f = fp::from_int(x, dbl, u, dbl);
                        let scale = if dbl { (0.5f64).powi(fbits as i32).to_bits() } else { (0.5f32).powi(fbits as i32).to_bits() as u64 };
                        put(&mut r, es, i, fmul(f, scale, dbl));
                    }
                    if scalar {
                        cpu.v[rd as usize] = [lane(r, es, 0), 0];
                    } else {
                        set_vq(cpu, rd, r, q);
                    }
                    return true;
                }
                (_, 0b11111) => {
                    // fcvtzs / fcvtzu (fixed point, vector)
                    if es < 32 {
                        return false;
                    }
                    let fbits = 2 * es - immhb;
                    let dbl = es == 64;
                    let n = if scalar { 1 } else { lanes(q, es) };
                    for i in 0..n {
                        let x = lane(a, es, i);
                        let scale = if dbl { (2.0f64).powi(fbits as i32).to_bits() } else { (2.0f32).powi(fbits as i32).to_bits() as u64 };
                        put(&mut r, es, i, fp::to_int(fmul(x, scale, dbl), dbl, dbl, u, Round::Zero));
                    }
                    if scalar {
                        cpu.v[rd as usize] = [lane(r, es, 0), 0];
                    } else {
                        set_vq(cpu, rd, r, q);
                    }
                    return true;
                }
                _ => {}
            }
            if !q && es == 64 && !scalar {
                return false;
            }
            if scalar && es != 64 {
                return false;
            }
            let n = if scalar { 1 } else { lanes(q, es) };
            for i in 0..n {
                let (x, acc) = (lane(a, es, i), lane(d0, es, i));
                let right = 2 * es - immhb; // shift for right shifts
                let left = immhb - es; // shift for left shifts
                let v = match (u, opcode) {
                    (false, 0b01010) => x << left,                                     // shl
                    (false, 0b00000) => (sx(x, es) >> right.min(63)) as u64,           // sshr
                    (true, 0b00000) => if right >= es { 0 } else { x >> right },       // ushr
                    (false, 0b00010) => acc.wrapping_add((sx(x, es) >> right.min(63)) as u64), // ssra
                    (true, 0b00010) => acc.wrapping_add(if right >= es { 0 } else { x >> right }), // usra
                    (true, 0b01000) => {
                        // sri
                        if right >= es {
                            acc
                        } else {
                            let m = (mask(es) as u64) >> right;
                            (acc & !m) | (x >> right)
                        }
                    }
                    (true, 0b01110) => {
                        // uqshl (immediate)
                        let r = (x as u128) << left;
                        r.min(mask(es)) as u64
                    }
                    (true, 0b01010) => {
                        // sli
                        let m = ((mask(es) as u64) << left) & mask(es) as u64;
                        (acc & !m) | ((x << left) & m)
                    }
                    (false, 0b00100) | (true, 0b00100) => {
                        // srshr / urshr
                        let x = if u { x as i128 } else { sx(x, es) as i128 };
                        ((x + (1i128 << (right - 1))) >> right) as u64
                    }
                    _ => return false,
                };
                put(&mut r, es, i, v);
            }
            if scalar {
                cpu.v[rd as usize] = [lane(r, es, 0), 0];
            } else {
                set_vq(cpu, rd, r, q);
            }
            true
        }
        Group::ThreeDiff => {
            let opcode = bits(w, 15, 12);
            if opcode == 0b1110 && !u {
                // pmull / pmull2: carry-less multiply (8-bit lanes or one 64-bit lane)
                let (a, b) = (vq(cpu, rn), vq(cpu, rm));
                let (ah, bh) = if q { (a >> 64, b >> 64) } else { (a, b) };
                let clmul = |x: u128, y: u128, n: u32| -> u128 {
                    let mut r = 0u128;
                    for k in 0..n {
                        if (y >> k) & 1 == 1 {
                            r ^= x << k;
                        }
                    }
                    r
                };
                let r = match size {
                    0 => {
                        let mut r = 0u128;
                        for i in 0..8 {
                            put(&mut r, 16, i, clmul(lane(ah, 8, i) as u128, lane(bh, 8, i) as u128, 8) as u64);
                        }
                        r
                    }
                    3 => clmul(ah & u64::MAX as u128, bh & u64::MAX as u128, 64),
                    _ => return false,
                };
                set_vq(cpu, rd, r, true);
                return true;
            }
            if size == 3 {
                return false;
            }
            let es = 8 << size; // narrow element
            let (a, b, d0) = (vq(cpu, rn), vq(cpu, rm), vq(cpu, rd));
            let (ah, bh) = if q { (a >> 64, b >> 64) } else { (a, b) };
            let mut r = 0u128;
            match opcode {
                // widening: saddl/uaddl, ssubl/usubl, smull/umull, smlal/umlal, smlsl/umlsl, sabdl/uabdl
                0b0000 | 0b0010 | 0b1100 | 0b1000 | 0b1010 | 0b0111 | 0b0101 => {
                    for i in 0..(64 / es) {
                        let (x, y) = (lane(ah, es, i), lane(bh, es, i));
                        let (x, y) = if u { (x as i128, y as i128) } else { (sx(x, es) as i128, sx(y, es) as i128) };
                        let acc = lane(d0, 2 * es, i) as i128;
                        let v = match opcode {
                            0b0000 => x + y,
                            0b0010 => x - y,
                            0b1100 => x * y,
                            0b1000 => acc + x * y,
                            0b1010 => acc - x * y,
                            0b0111 => (x - y).abs(),
                            _ => acc + (x - y).abs(), // sabal / uabal
                        };
                        put(&mut r, 2 * es, i, v as u64);
                    }
                    set_vq(cpu, rd, r, true);
                    true
                }
                // saddw / uaddw / ssubw / usubw (and the "2" forms)
                0b0001 | 0b0011 => {
                    for i in 0..(64 / es) {
                        let x = lane(a, 2 * es, i);
                        let y = lane(bh, es, i);
                        let y = if u { y } else { sx(y, es) as u64 };
                        let v = if opcode == 0b0001 { x.wrapping_add(y) } else { x.wrapping_sub(y) };
                        put(&mut r, 2 * es, i, v);
                    }
                    set_vq(cpu, rd, r, true);
                    true
                }
                // addhn / subhn (u: raddhn / rsubhn)
                0b0100 | 0b0110 => {
                    let mut v = if q { d0 & u64::MAX as u128 } else { 0 };
                    for i in 0..(64 / es) {
                        let (x, y) = (lane(a, 2 * es, i) as u128, lane(b, 2 * es, i) as u128);
                        let mut s = if opcode == 0b0100 { x.wrapping_add(y) } else { x.wrapping_sub(y) } & mask(2 * es);
                        if u {
                            s += 1u128 << (es - 1);
                        }
                        put(&mut v, es, i + if q { 64 / es } else { 0 }, (s >> es) as u64);
                    }
                    set_vq(cpu, rd, v, true);
                    true
                }
                _ => false,
            }
        }
        Group::Permute => {
            let opcode = bits(w, 14, 12);
            let es = 8 << size;
            if !q && es == 64 {
                return false;
            }
            let n = lanes(q, es);
            let (a, b) = (vq(cpu, rn), vq(cpu, rm));
            let mut r = 0u128;
            for i in 0..n {
                let v = match opcode {
                    0b001 => {
                        // uzp1: even elements of a then b
                        let k = 2 * i;
                        if k < n { lane(a, es, k) } else { lane(b, es, k - n) }
                    }
                    0b101 => {
                        // uzp2: odd elements
                        let k = 2 * i + 1;
                        if k < n { lane(a, es, k) } else { lane(b, es, k - n) }
                    }
                    0b010 => {
                        // trn1
                        if i % 2 == 0 { lane(a, es, i) } else { lane(b, es, i - 1) }
                    }
                    0b110 => {
                        // trn2
                        if i % 2 == 0 { lane(a, es, i + 1) } else { lane(b, es, i) }
                    }
                    0b011 => {
                        // zip1: low halves interleaved
                        if i % 2 == 0 { lane(a, es, i / 2) } else { lane(b, es, i / 2) }
                    }
                    0b111 => {
                        // zip2: high halves interleaved
                        if i % 2 == 0 { lane(a, es, n / 2 + i / 2) } else { lane(b, es, n / 2 + i / 2) }
                    }
                    _ => return false,
                };
                put(&mut r, es, i, v);
            }
            set_vq(cpu, rd, r, q);
            true
        }
        Group::Extract => {
            let imm4 = bits(w, 14, 11);
            if !q && imm4 >= 8 {
                return false;
            }
            let (a, b) = (vq(cpu, rn), vq(cpu, rm));
            let bytes = if q { 16 } else { 8 };
            let mut r = 0u128;
            for i in 0..bytes {
                let k = i + imm4;
                let v = if k < bytes { lane(a, 8, k) } else { lane(b, 8, k - bytes) };
                put(&mut r, 8, i, v);
            }
            set_vq(cpu, rd, r, q);
            true
        }
        Group::Table => {
            let len = bits(w, 14, 13) + 1;
            let tbx = bit(w, 12);
            let idx = vq(cpu, rm);
            let d0 = vq(cpu, rd);
            let table: Vec<u128> = (0..len).map(|k| vq(cpu, (rn + k) % 32)).collect();
            let bytes = if q { 16 } else { 8 };
            let mut r = 0u128;
            for i in 0..bytes {
                let k = lane(idx, 8, i) as u32;
                let v = if k < 16 * len { lane(table[(k / 16) as usize], 8, k % 16) } else if tbx { lane(d0, 8, i) } else { 0 };
                put(&mut r, 8, i, v);
            }
            set_vq(cpu, rd, r, q);
            true
        }
        Group::ScalarCopy => {
            // DUP (element, scalar): Vd = Vn[index]
            let imm5 = bits(w, 20, 16);
            if imm5 & 0xf == 0 {
                return false;
            }
            let sz = imm5.trailing_zeros();
            let es = 8 << sz;
            let index = imm5 >> (sz + 1);
            let v = lane(vq(cpu, rn), es, index);
            cpu.v[rd as usize] = [v, 0];
            true
        }
        Group::OrrBicImm => {
            let op = bit(w, 29);
            let cmode = bits(w, 15, 12);
            let imm8 = ((bits(w, 18, 16) << 5) | bits(w, 9, 5)) as u64;
            let rep32 = |v: u64| v | v << 32;
            let rep16 = |v: u64| v | v << 16 | v << 32 | v << 48;
            let imm = match cmode >> 1 {
                0 => rep32(imm8),
                1 => rep32(imm8 << 8),
                2 => rep32(imm8 << 16),
                3 => rep32(imm8 << 24),
                4 => rep16(imm8),
                5 => rep16(imm8 << 8),
                _ => return false,
            };
            let imm = (imm as u128) | (imm as u128) << 64;
            let d0 = vq(cpu, rd);
            let r = if op { d0 & !imm } else { d0 | imm };
            set_vq(cpu, rd, r, q);
            true
        }
        Group::FixedConv => {
            // scvtf / ucvtf / fcvtzs / fcvtzu with fractional bits (scalar)
            let sf = bit(w, 31);
            let dbl = bits(w, 23, 22) == 1;
            let rmode = bits(w, 20, 19);
            let opcode = bits(w, 18, 16);
            let scale = bits(w, 15, 10);
            let fbits = 64 - scale;
            if !sf && scale < 32 {
                return false;
            }
            match (rmode, opcode) {
                (0, 2) | (0, 3) => {
                    let src = if rn == 31 { 0 } else { cpu.x[rn as usize] };
                    let f = fp::from_int(src, sf, opcode == 3, dbl);
                    let sc = if dbl { (0.5f64).powi(fbits as i32).to_bits() } else { (0.5f32).powi(fbits as i32).to_bits() as u64 };
                    let r = fmul(f, sc, dbl);
                    cpu.v[rd as usize] = [if dbl { r } else { r & 0xffff_ffff }, 0];
                    true
                }
                (3, 0) | (3, 1) => {
                    let x = cpu.v[rn as usize][0];
                    let x = if dbl { x } else { x & 0xffff_ffff };
                    let sc = if dbl { (2.0f64).powi(fbits as i32).to_bits() } else { (2.0f32).powi(fbits as i32).to_bits() as u64 };
                    let r = fp::to_int(fmul(x, sc, dbl), dbl, sf, opcode == 1, Round::Zero);
                    if rd != 31 {
                        cpu.x[rd as usize] = if sf { r } else { r & 0xffff_ffff };
                    }
                    true
                }
                _ => false,
            }
        }
        Group::LdStMulti | Group::LdStSingle => false,
    }
}

// ----- structure loads and stores -----

fn ldst_supported(w: u32, g: Group) -> bool {
    match g {
        Group::LdStMulti => {
            let selem = match bits(w, 15, 12) {
                0b0111 | 0b1010 | 0b0110 | 0b0010 => 1,
                0b1000 => 2,
                0b0100 => 3,
                0b0000 => 4,
                _ => return false,
            };
            !(bits(w, 11, 10) == 3 && !bit(w, 30) && selem > 1)
        }
        Group::LdStSingle => {
            let (opcode, s, size) = (bits(w, 15, 13), bit(w, 12), bits(w, 11, 10));
            match opcode >> 1 {
                0 => true,                             // bytes
                1 => size & 1 == 0,                    // halfwords
                2 => size == 0 || (size == 1 && !s),   // words / doublewords
                _ => bit(w, 22) && !s,                 // ld1r..ld4r (loads only)
            }
        }
        _ => false,
    }
}

fn base_and_writeback(cpu: &Cpu, w: u32) -> (u64, Option<u64>) {
    let rn = bits(w, 9, 5);
    let base = if rn == 31 { cpu.sp } else { cpu.x[rn as usize] };
    let post = bit(w, 23);
    if !post {
        return (base, None);
    }
    (base, Some(bits(w, 20, 16) as u64)) // Rm (31 = immediate)
}

fn ldst(cpu: &mut Cpu, w: u32, g: Group) -> bool {
    let q = bit(w, 30);
    let load = bit(w, 22);
    let rt = bits(w, 4, 0);
    let (base, post) = base_and_writeback(cpu, w);
    let total: u64;
    match g {
        Group::LdStMulti => {
            let opcode = bits(w, 15, 12);
            let es = 8u32 << bits(w, 11, 10);
            let (regs, selem) = match opcode {
                0b0111 => (1, 1),
                0b1010 => (2, 1),
                0b0110 => (3, 1),
                0b0010 => (4, 1),
                0b1000 => (2, 2),
                0b0100 => (3, 3),
                0b0000 => (4, 4),
                _ => return false,
            };
            let nl = lanes(q, es);
            let bytes = es / 8;
            let mut addr = base;
            let regs_total = if selem == 1 { regs } else { selem };
            let mut vals: Vec<u128> = (0..regs_total).map(|k| vq(cpu, (rt + k) % 32)).collect();
            if selem == 1 {
                for k in 0..regs {
                    for e in 0..nl {
                        let a = addr + ((k * nl + e) * bytes) as u64;
                        if load {
                            let v = unsafe { read_elem(a, bytes) };
                            put(&mut vals[k as usize], es, e, v);
                        } else {
                            unsafe { write_elem(a, bytes, lane(vals[k as usize], es, e)) };
                        }
                    }
                }
                addr += (regs * nl * bytes) as u64;
            } else {
                // interleaved: element e of every register in turn
                for e in 0..nl {
                    for k in 0..selem {
                        if load {
                            let v = unsafe { read_elem(addr, bytes) };
                            put(&mut vals[k as usize], es, e, v);
                        } else {
                            unsafe { write_elem(addr, bytes, lane(vals[k as usize], es, e)) };
                        }
                        addr += bytes as u64;
                    }
                }
            }
            if load {
                for (k, v) in vals.iter().enumerate() {
                    set_vq(cpu, (rt + k as u32) % 32, *v, q);
                }
            }
            total = addr - base;
        }
        Group::LdStSingle => {
            let r = bit(w, 21);
            let opcode = bits(w, 15, 13);
            let s = bit(w, 12);
            let size = bits(w, 11, 10);
            let selem = ((opcode & 1) << 1 | r as u32) + 1;
            if opcode >= 0b110 {
                // ld1r..ld4r: replicate
                let es = 8u32 << size;
                let bytes = es / 8;
                for k in 0..selem {
                    let v = unsafe { read_elem(base + (k * bytes) as u64, bytes) };
                    let mut reg = 0u128;
                    for e in 0..lanes(q, es) {
                        put(&mut reg, es, e, v);
                    }
                    set_vq(cpu, (rt + k) % 32, reg, q);
                }
                total = (selem * bytes) as u64;
            } else {
                let (es, index) = match opcode >> 1 {
                    0 => (8, (q as u32) << 3 | (s as u32) << 2 | size),
                    1 => (16, (q as u32) << 2 | (s as u32) << 1 | (size >> 1)),
                    _ => {
                        if size & 1 == 0 {
                            (32, (q as u32) << 1 | s as u32)
                        } else {
                            (64, q as u32)
                        }
                    }
                };
                let bytes = es / 8;
                for k in 0..selem {
                    let a = base + (k * bytes) as u64;
                    let reg = (rt + k) % 32;
                    if load {
                        let mut v = vq(cpu, reg);
                        put(&mut v, es, index, unsafe { read_elem(a, bytes) });
                        set_vq(cpu, reg, v, true);
                    } else {
                        unsafe { write_elem(a, bytes, lane(vq(cpu, reg), es, index)) };
                    }
                }
                total = (selem * bytes) as u64;
            }
        }
        _ => return false,
    }
    if let Some(rm) = post {
        let rn = bits(w, 9, 5);
        let inc = if rm == 31 { total } else { cpu.x[rm as usize] };
        let nb = base.wrapping_add(inc);
        if rn == 31 {
            cpu.sp = nb;
        } else {
            cpu.x[rn as usize] = nb;
        }
    }
    true
}

unsafe fn read_elem(a: u64, bytes: u32) -> u64 {
    unsafe {
        match bytes {
            1 => *(a as *const u8) as u64,
            2 => (a as *const u16).read_unaligned() as u64,
            4 => (a as *const u32).read_unaligned() as u64,
            _ => (a as *const u64).read_unaligned(),
        }
    }
}

unsafe fn write_elem(a: u64, bytes: u32, v: u64) {
    unsafe {
        match bytes {
            1 => *(a as *mut u8) = v as u8,
            2 => (a as *mut u16).write_unaligned(v as u16),
            4 => (a as *mut u32).write_unaligned(v as u32),
            _ => (a as *mut u64).write_unaligned(v),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_follow_a64() {
        // Values worked out from the A64 pseudocode.
        assert_eq!(festimate(0x3f80_0000, false, false), 0x3f7f_8000); // frecpe 1.0
        assert_eq!(festimate(0x3f80_0000, false, true), 0x3f7f_8000); // frsqrte 1.0
        assert_eq!(festimate(0x4080_0000, false, true), 0x3eff_8000); // frsqrte 4.0
        assert_eq!(festimate(0x0002_007b, false, false), 0x7f80_0000); // below 2^-128: inf
        assert_eq!(festimate(0x8000_0000, false, false), 0xff80_0000); // -0 -> -inf
        assert_eq!(festimate(0xbf80_0000, false, true), 0x7fc0_0000); // negative: default NaN
        assert_eq!(festimate(0x3ff0_0000_0000_0000, true, false), 0x3fef_f000_0000_0000);
    }

    #[test]
    fn step_is_fused() {
        // 2 - a*b rounded once (unfused gives 0xc03191a0).
        assert_eq!(frecps(0x4009_21fb, 0x400e_9bfc, false, false), 0xc031_919f);
    }
}
