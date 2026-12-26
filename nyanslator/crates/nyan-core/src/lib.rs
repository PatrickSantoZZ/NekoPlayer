//! Nyanslator core: runs ARM64 (A64) code on x86-64.
//!
//! - [`decode`]: one instruction word to [`decode::Insn`].
//! - [`interp`]: the reference interpreter every faster path is checked against.
//! - [`jit`]: the translator to x86-64 ([`x64`] is its assembler).
//!
//! Platform independent: nothing here talks to an operating system, so the
//! core is built and tested on the developer's PC as well as in Android.

pub mod decode;
pub mod fp;
pub mod interp;
pub mod jit;
pub mod simd;
pub mod x64;
