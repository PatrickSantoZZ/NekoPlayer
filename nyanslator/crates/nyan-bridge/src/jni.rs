//! JNI for ARM code: its own JNIEnv and JavaVM.
//!
//! ARM code gets a JNIEnv whose function table holds thunks; the JNIEnv
//! remembers ART's JNIEnv, and each thunk calls ART's function with it.
//! Calls that pass the Java arguments as C varargs or a va_list (`CallIntMethod`,
//! `NewObject(V)`...) are converted to the jvalue-array form (`...A`): the
//! method's shorty, from ART's runtime callbacks, says how to read each
//! argument the A64 way. `RegisterNatives` turns ARM function pointers into
//! trampolines; `GetJavaVM`, `GetEnv` and `AttachCurrentThread` hand out the
//! ARM-side objects.

use std::cell::Cell;
use std::ffi::{CStr, c_char};
use std::sync::OnceLock;

use nyan_core::interp::Cpu;

use crate::thunks::{self, Conv};
use crate::{abi, log, trampoline};

const JNI_FUNCTIONS: usize = 233;

/// ARM-side JNIEnv / JavaVM: the function table, then ART's object.
#[repr(C)]
struct Shadow {
    functions: u64,
    host: u64,
}

/// ART's runtime callbacks (getMethodShorty and friends).
#[repr(C)]
pub struct RuntimeCallbacks {
    pub get_method_shorty: unsafe extern "C" fn(u64, u64) -> *const c_char,
    pub get_native_method_count: unsafe extern "C" fn(u64, u64) -> u32,
    pub get_native_methods: unsafe extern "C" fn(u64, u64, u64, u32) -> u32,
}

static RUNTIME: OnceLock<usize> = OnceLock::new();

pub fn set_runtime(cbs: *const RuntimeCallbacks) {
    let _ = RUNTIME.set(cbs as usize);
}

fn shorty_of_method(host_env: u64, mid: u64) -> Vec<u8> {
    let cbs = *RUNTIME.get().unwrap_or_else(|| log::fatal("JNI call before initialize")) as *const RuntimeCallbacks;
    let s = unsafe { ((*cbs).get_method_shorty)(host_env, mid) };
    unsafe { CStr::from_ptr(s) }.to_bytes().to_vec()
}

/// ART's function table and the ARM one (made from the first JNIEnv seen).
struct Tables {
    host: u64,
    guest: Box<[u64; JNI_FUNCTIONS]>,
}

static TABLES: OnceLock<Tables> = OnceLock::new();
static VM: OnceLock<(u64, u64)> = OnceLock::new(); // (guest shadow, host vm)

thread_local! {
    static ENV: Cell<(u64, u64)> = const { Cell::new((0, 0)) }; // (host env, guest shadow)
}

/// Index of a varargs JNI function and its jvalue-array twin, with how many
/// fixed arguments come first (env included).
fn varargs_kind(i: usize) -> Option<(usize, usize, bool)> {
    // (A-variant index, fixed args, is a va_list "V" variant)
    let in_group = |start: usize, fixed: usize| {
        if i >= start && i < start + 30 {
            let k = (i - start) % 3;
            let a = start + (i - start) / 3 * 3 + 2;
            match k {
                0 => Some((a, fixed, false)),
                1 => Some((a, fixed, true)),
                _ => None,
            }
        } else {
            None
        }
    };
    match i {
        28 => Some((30, 3, false)),
        29 => Some((30, 3, true)),
        _ => in_group(34, 3).or_else(|| in_group(64, 4)).or_else(|| in_group(114, 3)),
    }
}

fn tables(host_env: u64) -> &'static Tables {
    TABLES.get_or_init(|| {
        let host = unsafe { *(host_env as *const u64) };
        let mut guest = Box::new([0u64; JNI_FUNCTIONS]);
        for (i, slot) in guest.iter_mut().enumerate().skip(4) {
            let f = unsafe { *((host + 8 * i as u64) as *const u64) };
            *slot = match i {
                _ if varargs_kind(i).is_some() => thunks::special("jni-varargs", call_varargs, i as u32),
                215 => thunks::special("RegisterNatives", register_natives, 0),
                219 => thunks::special("GetJavaVM", get_java_vm, 0),
                _ => thunks::host_function(f, Conv::JniEnv),
            };
        }
        Tables { host, guest }
    })
}

fn host_fn(i: usize) -> u64 {
    let t = TABLES.get().unwrap();
    unsafe { *((t.host + 8 * i as u64) as *const u64) }
}

/// The ARM-side JNIEnv for ART's `host_env` (one per thread).
pub fn guest_env(host_env: u64) -> u64 {
    if host_env == 0 {
        return 0;
    }
    ENV.with(|e| {
        let (h, g) = e.get();
        if h == host_env {
            return g;
        }
        let t = tables(host_env);
        let shadow = Box::into_raw(Box::new(Shadow { functions: t.guest.as_ptr() as u64, host: host_env })) as u64;
        e.set((host_env, shadow));
        shadow
    })
}

/// For x86 functions called from ARM code: this thread's ARM-side JNIEnv
/// or the ARM-side JavaVM become ART's (NDK functions such as
/// ANativeWindow_fromSurface take them first); anything else stays.
pub fn to_host(v: u64) -> u64 {
    if v == 0 {
        return 0;
    }
    let (h, g) = ENV.with(|e| e.get());
    if v == g {
        return h;
    }
    match VM.get() {
        Some(&(shadow, host)) if v == shadow => host,
        _ => v,
    }
}

/// ART's JNIEnv behind an ARM-side one.
pub fn host_env(guest: u64) -> u64 {
    unsafe { (*(guest as *const Shadow)).host }
}

/// The ARM-side JavaVM for ART's.
pub fn guest_vm(host_vm: u64) -> u64 {
    VM.get_or_init(|| {
        let host_table = unsafe { *(host_vm as *const u64) };
        let f = |i: u64| unsafe { *((host_table + 8 * i) as *const u64) };
        let table: Box<[u64; 8]> = Box::new([
            0,
            0,
            0,
            thunks::host_function(f(3), Conv::JavaVm), // DestroyJavaVM
            thunks::special("AttachCurrentThread", vm_attach, 4),
            thunks::host_function(f(5), Conv::JavaVm), // DetachCurrentThread
            thunks::special("GetEnv", vm_get_env, 6),
            thunks::special("AttachCurrentThreadAsDaemon", vm_attach, 7),
        ]);
        let shadow = Box::into_raw(Box::new(Shadow { functions: Box::into_raw(table) as u64, host: host_vm })) as u64;
        (shadow, host_vm)
    })
    .0
}

pub fn host_vm(guest: u64) -> u64 {
    unsafe { (*(guest as *const Shadow)).host }
}

fn call_x86(f: u64, args: &[u64]) -> abi::X86Ret {
    let mut x = [0u64; 8];
    x[..args.len()].copy_from_slice(args);
    unsafe { abi::call_host(f, &x, &[0; 8], 0, 0) }
}

/// GetEnv(vm, void** env, version) / AttachCurrentThread(vm, JNIEnv**, args):
/// ART fills in its JNIEnv; ARM code gets the shadow.
fn vm_attach(cpu: &mut Cpu, index: u32) {
    let host_table = unsafe { *(host_vm(cpu.x[0]) as *const u64) };
    let f = unsafe { *((host_table + 8 * index as u64) as *const u64) };
    let out = cpu.x[1];
    let r = call_x86(f, &[host_vm(cpu.x[0]), out, cpu.x[2]]);
    if r.rax as u32 == 0 && out != 0 {
        unsafe { *(out as *mut u64) = guest_env(*(out as *const u64)) };
    }
    cpu.x[0] = r.rax;
}

fn vm_get_env(cpu: &mut Cpu, index: u32) {
    vm_attach(cpu, index);
}

/// GetJavaVM(env, JavaVM**)
fn get_java_vm(cpu: &mut Cpu, _: u32) {
    let out = cpu.x[1];
    let r = call_x86(host_fn(219), &[host_env(cpu.x[0]), out]);
    if r.rax as u32 == 0 && out != 0 {
        unsafe { *(out as *mut u64) = guest_vm(*(out as *const u64)) };
    }
    cpu.x[0] = r.rax;
}

/// RegisterNatives(env, clazz, const JNINativeMethod*, jint): ARM function
/// pointers become trampolines.
fn register_natives(cpu: &mut Cpu, _: u32) {
    let (env, clazz, methods, n) = (cpu.x[0], cpu.x[1], cpu.x[2], cpu.x[3] as u32 as usize);
    let mut copy = vec![0u64; n * 3];
    for i in 0..n {
        let m = methods + 24 * i as u64;
        let (name, sig, fnptr) = unsafe { (*(m as *const u64), *((m + 8) as *const u64), *((m + 16) as *const u64)) };
        let shorty = trampoline::shorty_of(unsafe { CStr::from_ptr(sig as *const c_char) }.to_bytes());
        copy[3 * i] = name;
        copy[3 * i + 1] = sig;
        copy[3 * i + 2] = trampoline::make(fnptr, &shorty, trampoline::Kind::Jni);
    }
    let r = call_x86(host_fn(215), &[host_env(env), clazz, copy.as_ptr() as u64, n as u64]);
    cpu.x[0] = r.rax;
}

/// Reads A64 variadic arguments in order (after the fixed ones).
struct VarArgs {
    gp: Vec<u64>,
    fp: Vec<u64>,
    stack: u64,
}

impl VarArgs {
    fn int(&mut self) -> u64 {
        if !self.gp.is_empty() {
            self.gp.remove(0)
        } else {
            let v = unsafe { *(self.stack as *const u64) };
            self.stack += 8;
            v
        }
    }
    fn float(&mut self) -> u64 {
        if !self.fp.is_empty() {
            self.fp.remove(0)
        } else {
            let v = unsafe { *(self.stack as *const u64) };
            self.stack += 8;
            v
        }
    }
}

/// An A64 va_list: { __stack, __gr_top, __vr_top, __gr_offs, __vr_offs }.
struct VaList(u64);

impl VaList {
    fn int(&mut self) -> u64 {
        let p = self.0;
        let gr_offs = unsafe { *((p + 24) as *const i32) };
        if gr_offs < 0 {
            let top = unsafe { *((p + 8) as *const u64) };
            unsafe { *((p + 24) as *mut i32) = gr_offs + 8 };
            unsafe { *((top as i64 + gr_offs as i64) as *const u64) }
        } else {
            self.stack()
        }
    }
    fn float(&mut self) -> u64 {
        let p = self.0;
        let vr_offs = unsafe { *((p + 28) as *const i32) };
        if vr_offs < 0 {
            let top = unsafe { *((p + 16) as *const u64) };
            unsafe { *((p + 28) as *mut i32) = vr_offs + 16 };
            unsafe { *((top as i64 + vr_offs as i64) as *const u64) }
        } else {
            self.stack()
        }
    }
    fn stack(&mut self) -> u64 {
        let p = self.0;
        let s = unsafe { *(p as *const u64) };
        unsafe { *(p as *mut u64) = s + 8 };
        unsafe { *(s as *const u64) }
    }
}

/// Call<Type>Method / CallNonvirtual / CallStatic / NewObject in their
/// varargs and va_list forms, through the jvalue-array form.
fn call_varargs(cpu: &mut Cpu, index: u32) {
    let (a_index, fixed, is_va_list) = varargs_kind(index as usize).unwrap();
    let env = host_env(cpu.x[0]);
    let mid = cpu.x[fixed - 1];
    let shorty = shorty_of_method(env, mid);
    let mut values: Vec<u64> = Vec::with_capacity(shorty.len());
    let next = |float: bool, va: &mut Option<VaList>, vr: &mut VarArgs| -> u64 {
        match va {
            Some(l) => if float { l.float() } else { l.int() },
            None => if float { vr.float() } else { vr.int() },
        }
    };
    let mut va = is_va_list.then(|| VaList(cpu.x[fixed]));
    let mut vr = VarArgs { gp: cpu.x[fixed..8].to_vec(), fp: (0..8).map(|i| cpu.v[i][0]).collect(), stack: cpu.sp };
    for &t in shorty.iter().skip(1) {
        let v = match t {
            // C varargs promote float to double
            b'F' => (f64::from_bits(next(true, &mut va, &mut vr)) as f32).to_bits() as u64,
            b'D' => next(true, &mut va, &mut vr),
            b'Z' => next(false, &mut va, &mut vr) & 0xff,
            b'B' => next(false, &mut va, &mut vr) as i8 as u64,
            b'C' => next(false, &mut va, &mut vr) & 0xffff,
            b'S' => next(false, &mut va, &mut vr) as i16 as u64,
            b'I' => next(false, &mut va, &mut vr) as i32 as u64,
            _ => next(false, &mut va, &mut vr),
        };
        values.push(v);
    }
    let mut args: Vec<u64> = vec![env];
    args.extend_from_slice(&cpu.x[1..fixed]);
    args.push(values.as_ptr() as u64);
    let r = call_x86(host_fn(a_index), &args);
    cpu.x[0] = r.rax;
    cpu.v[0] = [r.xmm0, 0];
}
