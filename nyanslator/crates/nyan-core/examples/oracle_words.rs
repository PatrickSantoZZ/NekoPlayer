//! Developer tool: collects the distinct floating-point and SIMD instruction
//! words of real libraries that the decoder handles and that only work on
//! registers, for `tests/arm64/oracle.c` (run under Google's translator and
//! under Nyanslator; the outputs must match).
//!
//! `oracle_words [--mem|--int|--intmem] <out.bin> <lib.so>...`: with `--mem`,
//! the FP/SIMD loads and stores instead (base register not sp/x29/x30);
//! `--int` integer register instructions, `--intmem` integer loads, stores
//! and atomics.

use std::collections::BTreeSet;
use std::io::Write;

use nyan_core::decode::{Insn, decode};
use nyan_core::simd::{Group, classify};

/// Integer instructions without sp, x29 or x30 (register-only or memory).
fn wanted_int(w: u32, memory: bool) -> bool {
    let insn = decode(w);
    let text = format!("{insn:?}");
    if text.contains("Sp") || text.contains("X(29)") || text.contains("X(30)") {
        return false;
    }
    match insn {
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
        | Insn::CondCmp { .. } => !memory,
        Insn::Mem { .. }
        | Insn::Pair { .. }
        | Insn::LoadExcl { .. }
        | Insn::StoreExcl { .. }
        | Insn::AcqRel { .. }
        | Insn::LoadExclPair { .. }
        | Insn::StoreExclPair { .. }
        | Insn::Cas { .. }
        | Insn::Atomic { .. } => memory,
        _ => false,
    }
}

fn wanted_mem(w: u32) -> bool {
    let rn = (w >> 5) & 0x1f;
    let rm = (w >> 16) & 0x1f;
    if rn >= 29 || rm == 29 || rm == 30 {
        return false;
    }
    match decode(w) {
        Insn::Simd(_) => matches!(classify(w), Some(Group::LdStMulti | Group::LdStSingle)),
        Insn::FpMem { .. } | Insn::FpPair { .. } => true,
        _ => false,
    }
}

fn wanted(w: u32) -> bool {
    // Never write x29 (the harness's state pointer), x30 or sp.
    let rd = w & 0x1f;
    let writes_gp = matches!(decode(w), Insn::FpToInt { .. } | Insn::FmovToGp { .. } | Insn::MovToGp { .. })
        || classify(w) == Some(Group::FixedConv);
    if writes_gp && rd >= 29 {
        return false;
    }
    // Nor read them: x30 (code address) differs between runs.
    let rn = (w >> 5) & 0x1f;
    let reads_gp = matches!(decode(w), Insn::IntToFp { .. } | Insn::FmovFromGp { .. } | Insn::DupGp { .. } | Insn::InsGp { .. })
        || classify(w) == Some(Group::FixedConv);
    if reads_gp && (rn == 29 || rn == 30) {
        return false;
    }
    match decode(w) {
        Insn::Simd(_) => !matches!(classify(w), Some(Group::LdStMulti | Group::LdStSingle)),
        Insn::Fp1 { .. }
        | Insn::FpCvt { .. }
        | Insn::Fp2 { .. }
        | Insn::Fp3 { .. }
        | Insn::FpCmp { .. }
        | Insn::FpCcmp { .. }
        | Insn::FpCsel { .. }
        | Insn::FpImm { .. }
        | Insn::FpToInt { .. }
        | Insn::IntToFp { .. }
        | Insn::FmovToGp { .. }
        | Insn::FmovFromGp { .. }
        | Insn::Movi { .. }
        | Insn::VecLogic { .. }
        | Insn::DupGp { .. }
        | Insn::DupElem { .. }
        | Insn::InsGp { .. }
        | Insn::InsElem { .. }
        | Insn::MovToGp { .. } => true,
        _ => false,
    }
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().filter(|a| a.starts_with("--")).cloned().unwrap_or_default();
    let args = &args[!mode.is_empty() as usize..];
    let (out, libs) = args.split_first().expect("usage: oracle_words [--mem|--int|--intmem] <out.bin> <lib.so>...");
    let mut words = BTreeSet::new();
    for path in libs {
        let b = std::fs::read(path)?;
        if b.len() < 64 || &b[..4] != b"\x7fELF" || u16::from_le_bytes([b[18], b[19]]) != 183 {
            continue;
        }
        let shoff = u64::from_le_bytes(b[40..48].try_into().unwrap()) as usize;
        let shnum = u16::from_le_bytes([b[60], b[61]]) as usize;
        for i in 0..shnum {
            let sh = shoff + i * 64;
            if sh + 64 > b.len() {
                break;
            }
            let ty = u32::from_le_bytes(b[sh + 4..sh + 8].try_into().unwrap());
            let flags = u64::from_le_bytes(b[sh + 8..sh + 16].try_into().unwrap());
            if ty != 1 || flags & 4 == 0 {
                continue;
            }
            let off = u64::from_le_bytes(b[sh + 24..sh + 32].try_into().unwrap()) as usize;
            let size = u64::from_le_bytes(b[sh + 32..sh + 40].try_into().unwrap()) as usize;
            for c in b[off..(off + size).min(b.len())].chunks_exact(4) {
                let w = u32::from_le_bytes(c.try_into().unwrap());
                let keep = match mode.as_str() {
                    "--mem" => wanted_mem(w),
                    "--int" => wanted_int(w, false),
                    "--intmem" => wanted_int(w, true),
                    _ => wanted(w),
                };
                if keep {
                    words.insert(w);
                }
            }
        }
    }
    let mut f = std::fs::File::create(out)?;
    for w in &words {
        f.write_all(&w.to_le_bytes())?;
    }
    println!("{} distinct words", words.len());
    Ok(())
}
