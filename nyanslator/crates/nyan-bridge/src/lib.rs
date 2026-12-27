//! libnyanslator.so: Nyanslator as Android's native bridge.
//!
//! ART loads this library by name (`ro.dalvik.vm.native.bridge`, see
//! NekoPlayer's boot setup) and drives it through `NativeBridgeItf`: it asks
//! whether an app's libraries are ARM, has them loaded, and gets x86
//! trampolines for their JNI functions. ARM code runs translated by
//! `nyan_core`; calls into Android's own libraries go through thunks.
#![cfg(target_os = "android")]

mod abi;
mod crash;
mod format;
mod gl;
mod guest;
mod host;
mod jni;
mod loader;
mod log;
mod prof;
mod signals;
mod syscall;
mod sys;
mod thunks;
mod trampoline;
mod wrap;

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Mutex;

use loader::SearchPath;

/// Interface version: 8 (IDENTIFY_NATIVELY_BRIDGED_FUNCTION_POINTERS).
const VERSION: u32 = 8;

#[repr(C)]
pub struct RuntimeValues {
    os_arch: *const c_char,
    cpu_abi: *const c_char,
    cpu_abi2: *const c_char,
    supported_abis: *const *const c_char,
    abi_count: i32,
}

unsafe impl Sync for RuntimeValues {}

struct Abis([*const c_char; 1]);
unsafe impl Sync for Abis {}
static ABIS: Abis = Abis([c"arm64-v8a".as_ptr()]);

static APP_ENV: RuntimeValues = RuntimeValues {
    os_arch: c"aarch64".as_ptr(),
    cpu_abi: c"arm64-v8a".as_ptr(),
    cpu_abi2: c"".as_ptr(),
    supported_abis: ABIS.0.as_ptr(),
    abi_count: 1,
};

/// A namespace ART creates for an app's class loader: where its ARM
/// libraries are.
struct Namespace {
    search: SearchPath,
}

static LAST_ERROR: Mutex<Option<CString>> = Mutex::new(None);

fn set_error(e: &str) {
    log::warn(e);
    *LAST_ERROR.lock().unwrap() = CString::new(e.replace('\0', " ")).ok();
}

fn s(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn is_arm_elf(path: &str) -> bool {
    use std::io::Read;
    let mut h = [0u8; 20];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut h)).is_ok() && &h[..4] == b"\x7fELF" && h[18] == 183
}

extern "C" fn initialize(cbs: *const jni::RuntimeCallbacks, private_dir: *const c_char, isa: *const c_char) -> bool {
    if !log::guard(&s(private_dir)) {
        return false;
    }
    // Developer switch: debug.nyanslator.globals=<n> sets the number of
    // global registers of the translator (see nyan-core's jit.rs).
    // debug.nyanslator.interp_atomics=1: LDXR/STXR and BFI/BFXIL through
    // the interpreter (comparison runs).
    if prop_value("debug.nyanslator.interp_atomics").as_deref() == Some("1") {
        unsafe { std::env::set_var("NYAN_INTERP_ATOMICS", "1") };
    }
    // debug.nyanslator.shared=0: a cache of translated code per thread
    // instead of one per process (comparison runs).
    if prop_value("debug.nyanslator.shared").as_deref() == Some("0") {
        unsafe { std::env::set_var("NYAN_PRIVATE_CACHE", "1") };
    }
    if let Some(n) = prop_value("debug.nyanslator.globals") {
        // SAFETY: before any thread runs ARM code; nothing reads the
        // environment concurrently this early.
        unsafe { std::env::set_var("NYAN_GLOBALS", n) };
    }
    // debug.nyanslator.native_calls=0: BL / RET through the lookup table
    // instead of x86 call / ret (comparison runs).
    if prop_value("debug.nyanslator.native_calls").as_deref() == Some("0") {
        unsafe { std::env::set_var("NYAN_NO_NATIVE_CALLS", "1") };
    }
    // debug.nyanslator.mfence=1: mfence for barriers and release stores
    // (comparison runs).
    if prop_value("debug.nyanslator.mfence").as_deref() == Some("1") {
        unsafe { std::env::set_var("NYAN_MFENCE", "1") };
    }
    // debug.nyanslator.inline=0: no small functions translated into their
    // callers' regions (comparison runs).
    if prop_value("debug.nyanslator.inline").as_deref() == Some("0") {
        unsafe { std::env::set_var("NYAN_INLINE", "0") };
    }
    // debug.nyanslator.huge=1: 2 MiB pages for translated code (comparison
    // runs; no gain measured in the emulator).
    if prop_value("debug.nyanslator.huge").as_deref() == Some("1") {
        unsafe { std::env::set_var("NYAN_HUGE", "1") };
    }
    // Host calls straight from translated code; debug.nyanslator.inline_calls=0
    // sends each through the guest loop instead (comparison runs).
    if prop_value("debug.nyanslator.inline_calls").as_deref() != Some("0") {
        nyan_core::jit::set_inline_svc(thunks::HOSTCALL, guest::inline_hostcall);
    }
    jni::set_runtime(cbs);
    crash::install();
    guest::start_watchdog();
    guest::start_wallprof();
    guest::start_diagnostics();
    prof::init();
    log::info(&format!("Nyanslator {} ready (app data {}, {})", env!("CARGO_PKG_VERSION"), s(private_dir), s(isa)));
    true
}

extern "C" fn load_library(path: *const c_char, _flag: i32) -> *mut c_void {
    load(&s(path), SearchPath::default())
}

fn load(path: &str, search: SearchPath) -> *mut c_void {
    for d in &search.dirs {
        let mut dirs = wrap::SEARCH.lock().unwrap();
        if !dirs.contains(d) {
            dirs.push(d.clone());
        }
    }
    match loader::load(path, &search) {
        Ok(lib) => std::sync::Arc::into_raw(lib) as *mut c_void,
        Err(e) => {
            set_error(&format!("cannot load {path}: {e}"));
            std::ptr::null_mut()
        }
    }
}

fn trampoline_for(handle: *mut c_void, name: *const c_char, shorty: *const c_char, call_type: u32) -> *mut c_void {
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    let lib = unsafe { &*(handle as *const loader::GuestLib) };
    let name = s(name);
    let Some(sym) = lib.symbols.get(&name) else {
        return std::ptr::null_mut();
    };
    let kind = if name == "JNI_OnLoad" {
        trampoline::Kind::OnLoad
    } else if call_type == 2 {
        trampoline::Kind::Critical
    } else {
        trampoline::Kind::Jni
    };
    let shorty = if shorty.is_null() { b"V".to_vec() } else { unsafe { CStr::from_ptr(shorty) }.to_bytes().to_vec() };
    trampoline::make(sym.addr, &shorty, kind) as *mut c_void
}

extern "C" fn get_trampoline(handle: *mut c_void, name: *const c_char, shorty: *const c_char, _len: u32) -> *mut c_void {
    trampoline_for(handle, name, shorty, 1)
}

extern "C" fn get_trampoline2(handle: *mut c_void, name: *const c_char, shorty: *const c_char, _len: u32, call_type: u32) -> *mut c_void {
    trampoline_for(handle, name, shorty, call_type)
}

extern "C" fn get_trampoline_for_fn(method: *const c_void, shorty: *const c_char, _len: u32, call_type: u32) -> *mut c_void {
    // ART also passes pointers that are x86 already (our own trampolines,
    // from RegisterNatives through the shadow JNIEnv): those stay as they are.
    if loader::lib_at(method as u64).is_none() {
        return method as *mut c_void;
    }
    let shorty = if shorty.is_null() { b"V".to_vec() } else { unsafe { CStr::from_ptr(shorty) }.to_bytes().to_vec() };
    let kind = if call_type == 2 { trampoline::Kind::Critical } else { trampoline::Kind::Jni };
    trampoline::make(method as u64, &shorty, kind) as *mut c_void
}

extern "C" fn is_bridged_fn(method: *const c_void) -> bool {
    loader::lib_at(method as u64).is_some()
}

extern "C" fn is_supported(path: *const c_char) -> bool {
    is_arm_elf(&s(path))
}

extern "C" fn is_path_supported(path: *const c_char) -> bool {
    let p = s(path);
    p.split(':').any(|d| d.contains("/arm64") || d.contains("arm64-v8a") || d.ends_with("/lib/arm"))
}

extern "C" fn get_app_env(_isa: *const c_char) -> *const RuntimeValues {
    &APP_ENV
}

extern "C" fn is_compatible_with(version: u32) -> bool {
    version <= VERSION
}

extern "C" fn get_signal_handler(_sig: i32) -> *const c_void {
    std::ptr::null()
}

extern "C" fn unload_library(_handle: *mut c_void) -> i32 {
    0
}

extern "C" fn get_error() -> *const c_char {
    LAST_ERROR.lock().unwrap().as_ref().map_or(std::ptr::null(), |c| c.as_ptr())
}

extern "C" fn init_anonymous_namespace(_a: *const c_char, _b: *const c_char) -> bool {
    true
}

extern "C" fn create_namespace(
    _name: *const c_char,
    ld_library_path: *const c_char,
    default_library_path: *const c_char,
    _type: u64,
    _permitted: *const c_char,
    _parent: *mut c_void,
) -> *mut c_void {
    let mut dirs: Vec<String> = Vec::new();
    for p in [s(ld_library_path), s(default_library_path)] {
        dirs.extend(p.split(':').filter(|d| !d.is_empty()).map(str::to_owned));
    }
    Box::into_raw(Box::new(Namespace { search: SearchPath { dirs } })) as *mut c_void
}

extern "C" fn link_namespaces(_from: *mut c_void, _to: *mut c_void, _libs: *const c_char) -> bool {
    true
}

extern "C" fn load_library_ext(path: *const c_char, _flag: i32, ns: *mut c_void) -> *mut c_void {
    let search = if ns.is_null() { SearchPath::default() } else { unsafe { &*(ns as *const Namespace) }.search.clone() };
    load(&s(path), search)
}

extern "C" fn get_vendor_namespace() -> *mut c_void {
    std::ptr::null_mut()
}

extern "C" fn get_exported_namespace(_name: *const c_char) -> *mut c_void {
    Box::into_raw(Box::new(Namespace { search: SearchPath::default() })) as *mut c_void
}

extern "C" fn pre_zygote_fork() {}

/// NativeBridgeCallbacks, in declaration order (see libnativebridge).
#[repr(C)]
pub struct NativeBridgeCallbacks {
    version: u32,
    initialize: extern "C" fn(*const jni::RuntimeCallbacks, *const c_char, *const c_char) -> bool,
    load_library: extern "C" fn(*const c_char, i32) -> *mut c_void,
    get_trampoline: extern "C" fn(*mut c_void, *const c_char, *const c_char, u32) -> *mut c_void,
    is_supported: extern "C" fn(*const c_char) -> bool,
    get_app_env: extern "C" fn(*const c_char) -> *const RuntimeValues,
    is_compatible_with: extern "C" fn(u32) -> bool,
    get_signal_handler: extern "C" fn(i32) -> *const c_void,
    unload_library: extern "C" fn(*mut c_void) -> i32,
    get_error: extern "C" fn() -> *const c_char,
    is_path_supported: extern "C" fn(*const c_char) -> bool,
    init_anonymous_namespace: extern "C" fn(*const c_char, *const c_char) -> bool,
    create_namespace: extern "C" fn(*const c_char, *const c_char, *const c_char, u64, *const c_char, *mut c_void) -> *mut c_void,
    link_namespaces: extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> bool,
    load_library_ext: extern "C" fn(*const c_char, i32, *mut c_void) -> *mut c_void,
    get_vendor_namespace: extern "C" fn() -> *mut c_void,
    get_exported_namespace: extern "C" fn(*const c_char) -> *mut c_void,
    pre_zygote_fork: extern "C" fn(),
    get_trampoline2: extern "C" fn(*mut c_void, *const c_char, *const c_char, u32, u32) -> *mut c_void,
    get_trampoline_for_fn: extern "C" fn(*const c_void, *const c_char, u32, u32) -> *mut c_void,
    is_bridged_fn: extern "C" fn(*const c_void) -> bool,
}

#[unsafe(no_mangle)]
#[used]
pub static NativeBridgeItf: NativeBridgeCallbacks = NativeBridgeCallbacks {
    version: VERSION,
    initialize,
    load_library,
    get_trampoline,
    is_supported,
    get_app_env,
    is_compatible_with,
    get_signal_handler,
    unload_library,
    get_error,
    is_path_supported,
    init_anonymous_namespace,
    create_namespace,
    link_namespaces,
    load_library_ext,
    get_vendor_namespace,
    get_exported_namespace,
    pre_zygote_fork,
    get_trampoline2,
    get_trampoline_for_fn,
    is_bridged_fn,
};

/// An Android system property, if set and not empty.
pub fn prop_value(name: &str) -> Option<String> {
    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> i32;
    }
    let c = std::ffi::CString::new(name).ok()?;
    let mut v = [0 as c_char; 92];
    let n = unsafe { __system_property_get(c.as_ptr(), v.as_mut_ptr()) };
    (n > 0).then(|| unsafe { CStr::from_ptr(v.as_ptr()) }.to_string_lossy().into_owned())
}
