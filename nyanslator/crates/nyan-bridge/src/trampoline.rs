//! Trampolines: x86 functions that run an ARM function.
//!
//! ART calls native methods with the x86 calling convention and the JNI
//! arguments the method's shorty describes. Each trampoline is a stub
//!   mov r11, <descriptor>; mov rax, nyan_entry; jmp rax
//! `nyan_entry` (see `abi`) saves the arguments, and [`nyan_entry_rust`]
//! moves them into A64 registers by the shorty and runs the ARM function.

use std::sync::Mutex;

use crate::abi::{X86Args, X86Ret, nyan_entry};
use crate::{guest, jni, log, sys};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A JNI method: (JNIEnv*, jobject/jclass, args...).
    Jni,
    /// @CriticalNative: just the arguments.
    Critical,
    /// JNI_OnLoad(JavaVM*, void*).
    OnLoad,
    /// A C function with an unknown signature, called by x86 code through a
    /// plain function pointer (callbacks): every argument register and eight
    /// stack words are passed on.
    Native,
}

pub struct Desc {
    target: u64,
    kind: Kind,
    /// Return type, then parameter types (JNI shorty).
    shorty: Vec<u8>,
}

struct Stubs {
    next: u64,
    end: u64,
}

static STUBS: Mutex<Stubs> = Mutex::new(Stubs { next: 0, end: 0 });

/// An x86 function pointer that calls the ARM function `target`.
pub fn make(target: u64, shorty: &[u8], kind: Kind) -> u64 {
    let desc = Box::into_raw(Box::new(Desc { target, kind, shorty: shorty.to_vec() })) as u64;
    let mut s = STUBS.lock().unwrap();
    if s.next + 32 > s.end {
        let size = 1 << 20;
        let base = sys::mmap(0, size, sys::PROT_RWX, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
            .unwrap_or_else(|e| log::fatal(&format!("trampolines: mmap error {e}")));
        s.next = base;
        s.end = base + size;
    }
    let at = s.next;
    s.next += 32;
    let mut code = Vec::with_capacity(22);
    code.extend_from_slice(&[0x49, 0xbb]); // mov r11, imm64
    code.extend_from_slice(&desc.to_le_bytes());
    code.extend_from_slice(&[0x48, 0xb8]); // mov rax, imm64
    code.extend_from_slice(&(nyan_entry as *const () as u64).to_le_bytes());
    code.extend_from_slice(&[0xff, 0xe0]); // jmp rax
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    at
}

static NATIVE: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Descriptor for calling the ARM function `target` from x86 code that only
/// has its address (see `crash`: x86 code jumping into ARM code).
pub fn native_desc(target: u64) -> u64 {
    let mut all = NATIVE.lock().unwrap();
    if let Some(&(_, d)) = all.iter().find(|&&(t, _)| t == target) {
        return d;
    }
    let d = Box::into_raw(Box::new(Desc { target, kind: Kind::Native, shorty: b"J".to_vec() })) as u64;
    all.push((target, d));
    d
}

/// Address of the x86 entry stub (takes the descriptor in r11).
pub fn entry_address() -> u64 {
    nyan_entry as *const () as u64
}

/// x86 argument registers and stack, read in order.
struct X86Reader<'a> {
    a: &'a X86Args,
    gp: usize,
    fp: usize,
    stack: u64,
}

impl X86Reader<'_> {
    fn int(&mut self) -> u64 {
        if self.gp < 6 {
            self.gp += 1;
            self.a.gp[self.gp - 1]
        } else {
            self.stack_word()
        }
    }
    fn float(&mut self) -> u64 {
        if self.fp < 8 {
            self.fp += 1;
            self.a.fp[self.fp - 1]
        } else {
            self.stack_word()
        }
    }
    fn stack_word(&mut self) -> u64 {
        let w = unsafe { ((self.a.stack + 8 * self.stack) as *const u64).read() };
        self.stack += 1;
        w
    }
}

/// A64 argument registers and stack, filled in order.
#[derive(Default)]
pub struct A64Args {
    pub ints: Vec<u64>,
    pub floats: Vec<u64>,
    pub stack: Vec<u64>,
}

impl A64Args {
    pub fn int(&mut self, v: u64) {
        if self.ints.len() < 8 { self.ints.push(v) } else { self.stack.push(v) }
    }
    pub fn float(&mut self, v: u64) {
        if self.floats.len() < 8 { self.floats.push(v) } else { self.stack.push(v) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "sysv64" fn nyan_entry_rust(desc: *const Desc, args: *const X86Args, ret: *mut X86Ret) {
    let desc = unsafe { &*desc };
    let mut r = X86Reader { a: unsafe { &*args }, gp: 0, fp: 0, stack: 0 };
    let mut out = A64Args::default();
    match desc.kind {
        Kind::Native => {
            for _ in 0..8 {
                out.int(r.int()); // rdi..r9, then two stack words for x6, x7
            }
            for _ in 0..8 {
                out.float(r.float());
            }
            for _ in 0..8 {
                out.stack.push(r.stack_word());
            }
        }
        Kind::OnLoad => {
            let vm = r.int();
            out.int(jni::guest_vm(vm));
            out.int(r.int());
        }
        Kind::Jni | Kind::Critical => {
            if desc.kind == Kind::Jni {
                let env = r.int();
                out.int(jni::guest_env(env));
                out.int(r.int()); // jobject / jclass
            }
            for &t in desc.shorty.iter().skip(1) {
                match t {
                    b'F' | b'D' => out.float(r.float()),
                    _ => out.int(r.int()),
                }
            }
        }
    }
    let res = guest::call(desc.target, &out.ints, &out.floats, &out.stack);
    let ret = unsafe { &mut *ret };
    ret.rax = res.x0;
    ret.rdx = res.x1;
    ret.xmm0 = res.v0;
    if matches!(desc.kind, Kind::OnLoad | Kind::Native) {
        return;
    }
    // Narrow returns: ART reads the low bits; make them well defined anyway.
    ret.rax = match desc.shorty.first() {
        Some(b'Z') | Some(b'B') => res.x0 & 0xff,
        Some(b'C') | Some(b'S') => res.x0 & 0xffff,
        Some(b'I') => res.x0 & 0xffff_ffff,
        _ => res.x0,
    };
}

/// JNI shorty of a method signature like "(Ljava/lang/String;I[B)V".
pub fn shorty_of(signature: &[u8]) -> Vec<u8> {
    let mut params = Vec::new();
    let mut i = 1; // past '('
    let mut ret = b'V';
    let mut in_ret = false;
    while i < signature.len() {
        let c = signature[i];
        if c == b')' {
            in_ret = true;
            i += 1;
            continue;
        }
        let mut t = c;
        if c == b'[' {
            while i < signature.len() && signature[i] == b'[' {
                i += 1;
            }
            if i < signature.len() && signature[i] == b'L' {
                while i < signature.len() && signature[i] != b';' {
                    i += 1;
                }
            }
            t = b'L';
        } else if c == b'L' {
            while i < signature.len() && signature[i] != b';' {
                i += 1;
            }
        }
        if in_ret {
            ret = t;
            break;
        }
        params.push(t);
        i += 1;
    }
    let mut s = vec![ret];
    s.extend(params);
    s
}
