//! Calls across the architecture border, in x86-64 assembly.
//!
//! - [`call_host`]: ARM code calls an x86 function. A64 (AAPCS64) and x86-64
//!   (System V) both pass integer and floating-point arguments in separate
//!   register sequences and then on the stack, so a call can be converted
//!   without knowing the function's signature: x0..x5 go to the six x86
//!   integer registers, x6, x7 and the caller's stack words to the x86 stack,
//!   v0..v7 to xmm0..xmm7; al = 8 covers variadic callees. A callee that takes
//!   fewer arguments ignores the rest.
//! - The entry stubs (see `trampoline`) go the other way: an x86 caller's
//!   argument registers and stack are saved into an [`X86Args`] for Rust.

use std::arch::global_asm;

/// x86-64 argument state of a call, as the entry stub saves it.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct X86Args {
    /// rdi, rsi, rdx, rcx, r8, r9
    pub gp: [u64; 6],
    /// xmm0..xmm7 (low 64 bits)
    pub fp: [u64; 8],
    /// The caller's stack arguments (address of the first).
    pub stack: u64,
}

/// What an x86 function returned.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct X86Ret {
    pub rax: u64,
    pub rdx: u64,
    pub xmm0: u64,
    pub xmm1: u64,
}

unsafe extern "sysv64" {
    /// Calls `f` with `gp` in the integer registers, `fp` in xmm0..7 and
    /// `stack[..n]` as stack arguments.
    fn nyan_call_sysv(f: u64, gp: *const u64, fp: *const u64, stack: *const u64, n: u64, ret: *mut X86Ret);
}

/// Calls the x86 function `f` with the arguments of an A64 call in `cpu`
/// (x0..x7, v0..v7 and `extra_stack` words from the guest stack).
///
/// # Safety
/// Calls arbitrary code.
pub unsafe fn call_host(f: u64, x: &[u64; 8], v: &[u64; 8], guest_sp: u64, extra_stack: usize) -> X86Ret {
    let mut stack = [0u64; 2 + 16];
    stack[0] = x[6];
    stack[1] = x[7];
    let extra = extra_stack.min(16);
    for (i, slot) in stack[2..2 + extra].iter_mut().enumerate() {
        *slot = unsafe { *((guest_sp + 8 * i as u64) as *const u64) };
    }
    let mut ret = X86Ret::default();
    unsafe { nyan_call_sysv(f, x.as_ptr(), v.as_ptr(), stack.as_ptr(), (2 + extra) as u64, &mut ret) };
    ret
}

global_asm!(
    ".globl nyan_call_sysv",
    ".type nyan_call_sysv, @function",
    "nyan_call_sysv:",
    // rdi = f, rsi = gp[6], rdx = fp[8], rcx = stack, r8 = n, r9 = ret
    "push rbp",
    "mov rbp, rsp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "mov rbx, rdi",       // f
    "mov r12, rsi",       // gp
    "mov r13, r9",        // ret
    // Stack arguments: n words, 16-byte aligned at the call.
    "mov rax, r8",
    "shl rax, 3",
    "sub rsp, rax",
    "and rsp, -16",
    "xor r10, r10",
    "2:",
    "cmp r10, r8",
    "jae 3f",
    "mov rax, [rcx + r10*8]",
    "mov [rsp + r10*8], rax",
    "inc r10",
    "jmp 2b",
    "3:",
    "movq xmm0, [rdx]",
    "movq xmm1, [rdx + 8]",
    "movq xmm2, [rdx + 16]",
    "movq xmm3, [rdx + 24]",
    "movq xmm4, [rdx + 32]",
    "movq xmm5, [rdx + 40]",
    "movq xmm6, [rdx + 48]",
    "movq xmm7, [rdx + 56]",
    "mov rdi, [r12]",
    "mov rsi, [r12 + 8]",
    "mov rdx, [r12 + 16]",
    "mov rcx, [r12 + 24]",
    "mov r8, [r12 + 32]",
    "mov r9, [r12 + 40]",
    "mov eax, 8",         // variadic callees: up to 8 vector registers used
    "call rbx",
    "mov [r13], rax",
    "mov [r13 + 8], rdx",
    "movq [r13 + 16], xmm0",
    "movq [r13 + 24], xmm1",
    "lea rsp, [rbp - 32]",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size nyan_call_sysv, . - nyan_call_sysv",
    // Entry from x86 callers into a translated ARM function: every stub does
    //   mov r11, <descriptor>; jmp nyan_entry
    // nyan_entry saves the argument registers into an X86Args on its stack and
    // calls nyan_entry_rust(descriptor, &args, &ret); then returns rax, rdx, xmm0.
    ".globl nyan_entry",
    ".type nyan_entry, @function",
    "nyan_entry:",
    "push rbp",
    "mov rbp, rsp",
    "sub rsp, 160",       // X86Args (6*8 + 8*8 + 8 = 120) + X86Ret (32), aligned
    "mov [rsp], rdi",
    "mov [rsp + 8], rsi",
    "mov [rsp + 16], rdx",
    "mov [rsp + 24], rcx",
    "mov [rsp + 32], r8",
    "mov [rsp + 40], r9",
    "movq [rsp + 48], xmm0",
    "movq [rsp + 56], xmm1",
    "movq [rsp + 64], xmm2",
    "movq [rsp + 72], xmm3",
    "movq [rsp + 80], xmm4",
    "movq [rsp + 88], xmm5",
    "movq [rsp + 96], xmm6",
    "movq [rsp + 104], xmm7",
    "lea rax, [rbp + 16]",  // first stack argument of the caller
    "mov [rsp + 112], rax",
    "mov rdi, r11",
    "mov rsi, rsp",
    "lea rdx, [rsp + 120]",
    "call {entry}",
    "mov rax, [rsp + 120]",
    "mov rdx, [rsp + 128]",
    "movq xmm0, [rsp + 136]",
    "movq xmm1, [rsp + 144]",
    "leave",
    "ret",
    ".size nyan_entry, . - nyan_entry",
    entry = sym crate::trampoline::nyan_entry_rust,
);

unsafe extern "C" {
    pub fn nyan_entry();
}
