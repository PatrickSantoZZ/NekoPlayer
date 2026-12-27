//! libEGL.dll for NekoPlayer's DirectX renderer: sits between gfxstream and
//! ANGLE on Direct3D 11 (ANGLE's own libEGL, renamed libEGL_angle.dll, in
//! the same folder).
//!
//! ANGLE's D3D11 display has no EGL_KHR_fence_sync, and gfxstream creates an
//! EGL fence for every guest fence; without them the guest's frames never
//! complete (white screen, or a crash in older ANGLE builds). This library
//! adds fence syncs on Direct3D 11 event queries of ANGLE's own device:
//! like EGL fences they belong to the display, so gfxstream's sync thread can
//! wait on them from its own, unshared context. Everything else is exported
//! as a forwarder to ANGLE (see build.rs); gfxstream finds the sync functions
//! through eglGetProcAddress, which returns the ones here.
#![allow(non_snake_case, clippy::missing_safety_doc)]

// Stubs for ANGLE's other entry points (build.rs).
mod forward {
    use super::{GetProcAddress, angle_module};

    include!(concat!(env!("OUT_DIR"), "/forward.rs"));

    /// ANGLE's address of each stub's function (0 until the first call).
    pub static mut SLOTS: [usize; COUNT] = [0; COUNT];

    /// Fills SLOTS (idempotent: the addresses never change).
    extern "system" fn resolve() {
        unsafe {
            let module = angle_module();
            for (i, name) in NAMES.iter().enumerate() {
                let p = GetProcAddress(module, name.as_ptr()) as usize;
                // A missing function jumps to `missing` (returns 0).
                let p = if p == 0 { missing as *const () as usize } else { p };
                core::ptr::write_volatile(core::ptr::addr_of_mut!(SLOTS[i]), p);
            }
        }
    }

    extern "system" fn missing() -> usize {
        0
    }

    /// First call of a stub (r10 = its index): the argument registers saved
    /// around `resolve`, then on to the function.
    #[unsafe(naked)]
    unsafe extern "system" fn slow() {
        core::arch::naked_asm!(
            "push rcx",
            "push rdx",
            "push r8",
            "push r9",
            "push r10",
            "sub rsp, 0x60",
            "movdqu [rsp + 0x20], xmm0",
            "movdqu [rsp + 0x30], xmm1",
            "movdqu [rsp + 0x40], xmm2",
            "movdqu [rsp + 0x50], xmm3",
            "call {resolve}",
            "movdqu xmm0, [rsp + 0x20]",
            "movdqu xmm1, [rsp + 0x30]",
            "movdqu xmm2, [rsp + 0x40]",
            "movdqu xmm3, [rsp + 0x50]",
            "add rsp, 0x60",
            "pop r10",
            "pop r9",
            "pop r8",
            "pop rdx",
            "pop rcx",
            "lea r11, [rip + {slots}]",
            "jmp qword ptr [r11 + r10 * 8]",
            resolve = sym resolve,
            slots = sym SLOTS,
        )
    }
}

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

type EGLDisplay = *mut c_void;
type EGLSync = *mut c_void;
type EGLint = i32;
type EGLenum = u32;
type EGLBoolean = u32;
type EGLTime = u64;
type EGLAttrib = isize;

const EGL_TRUE: EGLBoolean = 1;
const EGL_FALSE: EGLBoolean = 0;
const EGL_NONE: EGLint = 0x3038;
const EGL_SYNC_FENCE: EGLenum = 0x30F9;
const EGL_SYNC_PRIOR_COMMANDS_COMPLETE: EGLint = 0x30F0;
const EGL_SYNC_STATUS: EGLint = 0x30F1;
const EGL_SIGNALED: EGLint = 0x30F2;
const EGL_UNSIGNALED: EGLint = 0x30F3;
const EGL_TIMEOUT_EXPIRED: EGLint = 0x30F5;
const EGL_CONDITION_SATISFIED: EGLint = 0x30F6;
const EGL_SYNC_TYPE: EGLint = 0x30F7;
const EGL_SYNC_CONDITION: EGLint = 0x30F8;
const EGL_SYNC_FLUSH_COMMANDS_BIT: EGLint = 0x0001;
const EGL_FOREVER: EGLTime = u64::MAX;
const EGL_DEVICE_EXT: EGLint = 0x322C;
const EGL_D3D11_DEVICE_ANGLE: EGLint = 0x33A1;

const D3D11_QUERY_EVENT: u32 = 0;
const D3D11_ASYNC_GETDATA_DONOTFLUSH: u32 = 1;
/// IID_ID3D11Multithread {9B7E4E00-342C-4106-A19F-4F2704F689F0}
const IID_ID3D11_MULTITHREAD: [u8; 16] =
    [0x00, 0x4e, 0x7e, 0x9b, 0x2c, 0x34, 0x06, 0x41, 0xa1, 0x9f, 0x4f, 0x27, 0x04, 0xf6, 0x89, 0xf0];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn GetModuleHandleExW(flags: u32, address: *const c_void, module: *mut *mut c_void) -> i32;
    fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, len: u32) -> u32;
}

type GetProc = unsafe extern "system" fn(*const c_char) -> *mut c_void;
type CreateSync = unsafe extern "system" fn(EGLDisplay, EGLenum, *const EGLint) -> EGLSync;
type ClientWait = unsafe extern "system" fn(EGLDisplay, EGLSync, EGLint, EGLTime) -> EGLint;
type WaitSync = unsafe extern "system" fn(EGLDisplay, EGLSync, EGLint) -> EGLint;
type GetSyncAttrib = unsafe extern "system" fn(EGLDisplay, EGLSync, EGLint, *mut EGLint) -> EGLBoolean;
type DestroySync = unsafe extern "system" fn(EGLDisplay, EGLSync) -> EGLBoolean;
type QueryDisplayAttrib = unsafe extern "system" fn(EGLDisplay, EGLint, *mut EGLAttrib) -> EGLBoolean;
type QueryDeviceAttrib = unsafe extern "system" fn(*mut c_void, EGLint, *mut EGLAttrib) -> EGLBoolean;
type GlFlush = unsafe extern "system" fn();

/// ANGLE's functions.
struct Angle {
    get_proc: GetProc,
    create_sync: Option<CreateSync>,
    client_wait: Option<ClientWait>,
    wait_sync: Option<WaitSync>,
    get_sync_attrib: Option<GetSyncAttrib>,
    destroy_sync: Option<DestroySync>,
    query_display_attrib: Option<QueryDisplayAttrib>,
    query_device_attrib: Option<QueryDeviceAttrib>,
    gl_flush: Option<GlFlush>,
}

fn log(msg: &str) {
    eprintln!("[neko-egl] {msg}");
}

/// libEGL_angle.dll from this library's folder (loaded once).
fn angle_module() -> *mut c_void {
    static MODULE: OnceLock<usize> = OnceLock::new();
    *MODULE.get_or_init(|| unsafe {
        let mut me = std::ptr::null_mut();
        // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | ..._UNCHANGED_REFCOUNT
        GetModuleHandleExW(0x4 | 0x2, angle_module as *const c_void, &mut me);
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(me, buf.as_mut_ptr(), buf.len() as u32) as usize;
        let path = String::from_utf16_lossy(&buf[..n]);
        let dir = std::path::Path::new(&path).parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let real: Vec<u16> = dir.join("libEGL_angle.dll").to_string_lossy().encode_utf16().chain([0]).collect();
        let module = LoadLibraryW(real.as_ptr());
        if module.is_null() {
            log("libEGL_angle.dll not found next to libEGL.dll");
            std::process::abort();
        }
        trace(); // installs the crash handler early when tracing
        module as usize
    }) as *mut c_void
}

/// ANGLE's functions this library uses itself.
fn angle() -> &'static Angle {
    static ANGLE: OnceLock<Angle> = OnceLock::new();
    ANGLE.get_or_init(|| unsafe {
        let module = angle_module();
        let get_proc: GetProc = std::mem::transmute(GetProcAddress(module, c"eglGetProcAddress".as_ptr()));
        let find = |name: &CStr| {
            let p = get_proc(name.as_ptr());
            if p.is_null() { GetProcAddress(module, name.as_ptr()) } else { p }
        };
        macro_rules! opt {
            ($name:expr) => {{
                let p = find($name);
                if p.is_null() { None } else { Some(std::mem::transmute::<*mut c_void, _>(p)) }
            }};
        }
        Angle {
            get_proc,
            create_sync: opt!(c"eglCreateSyncKHR"),
            client_wait: opt!(c"eglClientWaitSyncKHR"),
            wait_sync: opt!(c"eglWaitSyncKHR"),
            get_sync_attrib: opt!(c"eglGetSyncAttribKHR"),
            destroy_sync: opt!(c"eglDestroySyncKHR"),
            query_display_attrib: opt!(c"eglQueryDisplayAttribEXT"),
            query_device_attrib: opt!(c"eglQueryDeviceAttribEXT"),
            gl_flush: opt!(c"glFlush"),
        }
    })
}

/// COM method `index` of `obj`.
unsafe fn method(obj: *mut c_void, index: usize) -> *const c_void {
    unsafe { *(*(obj as *const *const *const c_void)).add(index) }
}

unsafe fn release(obj: *mut c_void) {
    unsafe {
        let f: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(method(obj, 2));
        f(obj);
    }
}

/// ANGLE's ID3D11Device and its immediate context for a display (raw
/// pointers as usize: the map is shared between threads).
fn d3d(dpy: EGLDisplay) -> Option<(usize, usize)> {
    static DEVICES: OnceLock<Mutex<HashMap<usize, Option<(usize, usize)>>>> = OnceLock::new();
    let devices = DEVICES.get_or_init(Default::default);
    let mut map = devices.lock().unwrap();
    *map.entry(dpy as usize).or_insert_with(|| unsafe {
        let a = angle();
        let (Some(qdisp), Some(qdev)) = (a.query_display_attrib, a.query_device_attrib) else {
            log("ANGLE has no EGL_EXT_device_query: no fences");
            return None;
        };
        let mut egl_device: EGLAttrib = 0;
        let mut device: EGLAttrib = 0;
        if qdisp(dpy, EGL_DEVICE_EXT, &mut egl_device) != EGL_TRUE
            || qdev(egl_device as *mut c_void, EGL_D3D11_DEVICE_ANGLE, &mut device) != EGL_TRUE
            || device == 0
        {
            log("no Direct3D 11 device behind this display: no fences");
            return None;
        }
        let device = device as *mut c_void;
        // ID3D11Device::GetImmediateContext (40)
        let get_ctx: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) = std::mem::transmute(method(device, 40));
        let mut ctx = std::ptr::null_mut();
        get_ctx(device, &mut ctx);
        if ctx.is_null() {
            log("no immediate context: no fences");
            return None;
        }
        // ANGLE drives the context from its threads; fences are made and waited
        // on from gfxstream's: let Direct3D lock around every context call.
        let qi: unsafe extern "system" fn(*mut c_void, *const [u8; 16], *mut *mut c_void) -> i32 =
            std::mem::transmute(method(ctx, 0));
        let mut mt = std::ptr::null_mut();
        if qi(ctx, &IID_ID3D11_MULTITHREAD, &mut mt) >= 0 && !mt.is_null() {
            // ID3D11Multithread::SetMultithreadProtected (5)
            let set: unsafe extern "system" fn(*mut c_void, i32) -> i32 = std::mem::transmute(method(mt, 5));
            set(mt, 1);
            release(mt);
        } else {
            log("ID3D11Multithread not available: fences without Direct3D's lock");
        }
        log("EGL fence syncs on Direct3D 11 event queries");
        Some((device as usize, ctx as usize))
    })
}

/// Our fences: handle -> ID3D11Query.
fn fences() -> &'static Mutex<HashMap<usize, usize>> {
    static FENCES: OnceLock<Mutex<HashMap<usize, usize>>> = OnceLock::new();
    FENCES.get_or_init(Default::default)
}

fn fence(sync: EGLSync) -> Option<usize> {
    fences().lock().unwrap().get(&(sync as usize)).copied()
}

/// ID3D11DeviceContext::GetData (29) on the event query: Some(true) done,
/// Some(false) not yet, None on an error (a lost device: treated as done).
unsafe fn query_done(ctx: usize, query: usize, flush: bool) -> Option<bool> {
    unsafe {
        let get_data: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, u32, u32) -> i32 =
            std::mem::transmute(method(ctx as *mut c_void, 29));
        let flags = if flush { 0 } else { D3D11_ASYNC_GETDATA_DONOTFLUSH };
        match get_data(ctx as *mut c_void, query as *mut c_void, std::ptr::null_mut(), 0, flags) {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglCreateSyncKHR(dpy: EGLDisplay, kind: EGLenum, attribs: *const EGLint) -> EGLSync {
    unsafe {
        let a = angle();
        let plain = kind == EGL_SYNC_FENCE && (attribs.is_null() || *attribs == EGL_NONE);
        let Some((device, ctx)) = plain.then(|| d3d(dpy)).flatten() else {
            return a.create_sync.map_or(std::ptr::null_mut(), |f| f(dpy, kind, attribs));
        };
        // ANGLE's pending work into the context first, then the marker.
        if let Some(flush) = a.gl_flush {
            flush();
        }
        let desc = [D3D11_QUERY_EVENT, 0u32];
        let mut query = std::ptr::null_mut();
        // ID3D11Device::CreateQuery (24)
        let create: unsafe extern "system" fn(*mut c_void, *const [u32; 2], *mut *mut c_void) -> i32 =
            std::mem::transmute(method(device as *mut c_void, 24));
        if create(device as *mut c_void, &desc, &mut query) < 0 || query.is_null() {
            log("CreateQuery failed");
            return std::ptr::null_mut();
        }
        // ID3D11DeviceContext::End (28)
        let end: unsafe extern "system" fn(*mut c_void, *mut c_void) = std::mem::transmute(method(ctx as *mut c_void, 28));
        end(ctx as *mut c_void, query);
        // The handle: a heap address nobody else hands out.
        let handle = Box::into_raw(Box::new(0u8)) as usize;
        fences().lock().unwrap().insert(handle, query as usize);
        handle as EGLSync
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglClientWaitSyncKHR(dpy: EGLDisplay, sync: EGLSync, flags: EGLint, timeout: EGLTime) -> EGLint {
    unsafe {
        let Some(query) = fence(sync) else {
            return angle().client_wait.map_or(EGL_FALSE as EGLint, |f| f(dpy, sync, flags, timeout));
        };
        let Some((_, ctx)) = d3d(dpy) else { return EGL_CONDITION_SATISFIED };
        let start = Instant::now();
        let mut flush = flags & EGL_SYNC_FLUSH_COMMANDS_BIT != 0;
        let mut spins = 0u32;
        loop {
            match query_done(ctx, query, flush) {
                Some(true) | None => return EGL_CONDITION_SATISFIED,
                Some(false) => {}
            }
            flush = false;
            if timeout != EGL_FOREVER && start.elapsed() >= Duration::from_nanos(timeout) {
                return EGL_TIMEOUT_EXPIRED;
            }
            // Short spins first (most fences are close to done), then sleeps.
            spins += 1;
            if spins < 64 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_micros(200));
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglWaitSyncKHR(dpy: EGLDisplay, sync: EGLSync, flags: EGLint) -> EGLint {
    unsafe {
        if fence(sync).is_some() {
            // One Direct3D 11 queue: later commands run after the fence anyway.
            return EGL_TRUE as EGLint;
        }
        angle().wait_sync.map_or(EGL_FALSE as EGLint, |f| f(dpy, sync, flags))
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglGetSyncAttribKHR(dpy: EGLDisplay, sync: EGLSync, attribute: EGLint, value: *mut EGLint) -> EGLBoolean {
    unsafe {
        let Some(query) = fence(sync) else {
            return angle().get_sync_attrib.map_or(EGL_FALSE, |f| f(dpy, sync, attribute, value));
        };
        if value.is_null() {
            return EGL_FALSE;
        }
        *value = match attribute {
            EGL_SYNC_TYPE => EGL_SYNC_FENCE as EGLint,
            EGL_SYNC_CONDITION => EGL_SYNC_PRIOR_COMMANDS_COMPLETE,
            EGL_SYNC_STATUS => match d3d(dpy).map(|(_, ctx)| query_done(ctx, query, false)) {
                Some(Some(false)) => EGL_UNSIGNALED,
                _ => EGL_SIGNALED,
            },
            _ => return EGL_FALSE,
        };
        EGL_TRUE
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglDestroySyncKHR(dpy: EGLDisplay, sync: EGLSync) -> EGLBoolean {
    unsafe {
        let removed = fences().lock().unwrap().remove(&(sync as usize));
        let Some(query) = removed else {
            return angle().destroy_sync.map_or(EGL_FALSE, |f| f(dpy, sync));
        };
        release(query as *mut c_void);
        drop(Box::from_raw(sync as *mut u8));
        EGL_TRUE
    }
}

const EGL_DIRECT_COMPOSITION_ANGLE: EGLint = 0x33A5;

/// ANGLE's function `name` (resolved once into `slot`).
unsafe fn angle_fn(slot: &OnceLock<usize>, name: &CStr) -> usize {
    *slot.get_or_init(|| unsafe { GetProcAddress(angle_module(), name.as_ptr()) as usize })
}

/// `attribs` (EGL_NONE-terminated pairs of `T`) with EGL_DIRECT_COMPOSITION_ANGLE set.
unsafe fn with_direct_composition<T: Copy + TryFrom<i32> + PartialEq>(attribs: *const T) -> Vec<T>
where
    i32: TryFrom<T>,
{
    unsafe {
        let none = T::try_from(EGL_NONE).ok().unwrap();
        let key = T::try_from(EGL_DIRECT_COMPOSITION_ANGLE).ok().unwrap();
        let yes = T::try_from(1).ok().unwrap();
        let mut list = Vec::new();
        if !attribs.is_null() {
            let mut p = attribs;
            while *p != none {
                if *p != key {
                    list.extend([*p, *p.add(1)]);
                }
                p = p.add(2);
            }
        }
        list.extend([key, yes, none]);
        list
    }
}

// Window surfaces through DirectComposition: a plain HWND swap chain's
// Present waits on the window's thread, and gfxstream presents while holding
// a lock that crosvm's window thread needs for the same window's messages (a
// deadlock: "not responding"). A composition swap chain presents without it.

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglCreateWindowSurface(dpy: EGLDisplay, config: *mut c_void, win: *mut c_void, attribs: *const EGLint) -> *mut c_void {
    unsafe {
        static REAL: OnceLock<usize> = OnceLock::new();
        let f: unsafe extern "system" fn(EGLDisplay, *mut c_void, *mut c_void, *const EGLint) -> *mut c_void =
            std::mem::transmute(angle_fn(&REAL, c"eglCreateWindowSurface"));
        if trace() {
            watch_window(win);
        }
        let list = with_direct_composition(attribs);
        let s = f(dpy, config, win, list.as_ptr());
        log(&format!("window surface through DirectComposition: {}", if s.is_null() { "failed" } else { "ok" }));
        if s.is_null() { f(dpy, config, win, attribs) } else { s }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglCreatePlatformWindowSurface(dpy: EGLDisplay, config: *mut c_void, win: *mut c_void, attribs: *const EGLAttrib) -> *mut c_void {
    unsafe {
        static REAL: OnceLock<usize> = OnceLock::new();
        let f: unsafe extern "system" fn(EGLDisplay, *mut c_void, *mut c_void, *const EGLAttrib) -> *mut c_void =
            std::mem::transmute(angle_fn(&REAL, c"eglCreatePlatformWindowSurface"));
        let list = with_direct_composition(attribs);
        let s = f(dpy, config, win, list.as_ptr());
        log(&format!("platform window surface through DirectComposition: {}", if s.is_null() { "failed" } else { "ok" }));
        if s.is_null() { f(dpy, config, win, attribs) } else { s }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglCreatePlatformWindowSurfaceEXT(dpy: EGLDisplay, config: *mut c_void, win: *mut c_void, attribs: *const EGLint) -> *mut c_void {
    unsafe {
        static REAL: OnceLock<usize> = OnceLock::new();
        let f: unsafe extern "system" fn(EGLDisplay, *mut c_void, *mut c_void, *const EGLint) -> *mut c_void =
            std::mem::transmute(angle_fn(&REAL, c"eglCreatePlatformWindowSurfaceEXT"));
        let list = with_direct_composition(attribs);
        let s = f(dpy, config, win, list.as_ptr());
        log(&format!("platform window surface (EXT) through DirectComposition: {}", if s.is_null() { "failed" } else { "ok" }));
        if s.is_null() { f(dpy, config, win, attribs) } else { s }
    }
}

/// Swaps without waiting for vertical blank (swap interval 0, set before a
/// surface's first swap): with a flip-model swap chain Present otherwise
/// blocks for free buffers while gfxstream holds a lock crosvm's window
/// thread needs. The frame is composed again by Windows anyway.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglSwapBuffers(dpy: EGLDisplay, surface: *mut c_void) -> EGLBoolean {
    unsafe {
        static REAL: OnceLock<usize> = OnceLock::new();
        static INTERVAL: OnceLock<usize> = OnceLock::new();
        static DONE: OnceLock<Mutex<std::collections::HashSet<usize>>> = OnceLock::new();
        let swap: unsafe extern "system" fn(EGLDisplay, *mut c_void) -> EGLBoolean = std::mem::transmute(angle_fn(&REAL, c"eglSwapBuffers"));
        let first = DONE.get_or_init(Default::default).lock().unwrap().insert(surface as usize);
        if first {
            let interval: unsafe extern "system" fn(EGLDisplay, EGLint) -> EGLBoolean = std::mem::transmute(angle_fn(&INTERVAL, c"eglSwapInterval"));
            let ok = interval(dpy, 0);
            log(&format!("swap interval 0 for surface {surface:?}: {}", if ok == EGL_TRUE { "ok" } else { "failed" }));
        }
        let start = Instant::now();
        let r = swap(dpy, surface);
        let took = start.elapsed();
        if took > Duration::from_millis(100) {
            log(&format!("eglSwapBuffers took {} ms", took.as_millis()));
        }
        r
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn eglGetProcAddress(name: *const c_char) -> *mut c_void {
    unsafe {
        if !name.is_null() {
            let own: Option<*mut c_void> = match CStr::from_ptr(name).to_bytes() {
                b"eglCreateSyncKHR" => Some(eglCreateSyncKHR as *mut c_void),
                b"eglClientWaitSyncKHR" => Some(eglClientWaitSyncKHR as *mut c_void),
                b"eglWaitSyncKHR" => Some(eglWaitSyncKHR as *mut c_void),
                b"eglGetSyncAttribKHR" => Some(eglGetSyncAttribKHR as *mut c_void),
                b"eglDestroySyncKHR" => Some(eglDestroySyncKHR as *mut c_void),
                b"eglGetProcAddress" => Some(eglGetProcAddress as *mut c_void),
                b"eglCreateWindowSurface" => Some(eglCreateWindowSurface as *mut c_void),
                b"eglSwapBuffers" => Some(eglSwapBuffers as *mut c_void),
                b"eglCreatePlatformWindowSurface" => Some(eglCreatePlatformWindowSurface as *mut c_void),
                b"eglCreatePlatformWindowSurfaceEXT" => Some(eglCreatePlatformWindowSurfaceEXT as *mut c_void),
                _ => None,
            };
            if let Some(p) = own {
                return p;
            }
            if trace() {
                let n = CStr::from_ptr(name).to_string_lossy();
                if n == "glFenceSync" {
                    let real = (angle().get_proc)(name);
                    REAL_FENCE.store(real as usize, std::sync::atomic::Ordering::Relaxed);
                    log("eglGetProcAddress(glFenceSync): traced");
                    return traced_fence_sync as *mut c_void;
                }
                let p = (angle().get_proc)(name);
                if p.is_null() || n.contains("Sync") || n.contains("Fence") {
                    log(&format!("eglGetProcAddress({n}) = {p:?}"));
                }
                return p;
            }
        }
        (angle().get_proc)(name)
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowLongPtrW(hwnd: *mut c_void, index: i32, value: isize) -> isize;
    fn CallWindowProcW(prev: isize, hwnd: *mut c_void, msg: u32, w: usize, l: isize) -> isize;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    fn GetCurrentThreadId() -> u32;
}

static PREV_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Diagnosis: the window's messages that take long in its window procedure.
unsafe fn watch_window(hwnd: *mut c_void) {
    unsafe {
        let owner = GetWindowThreadProcessId(hwnd, std::ptr::null_mut());
        let prev = SetWindowLongPtrW(hwnd, -4 /* GWLP_WNDPROC */, watched_proc as *const () as isize);
        PREV_PROC.store(prev, std::sync::atomic::Ordering::SeqCst);
        log(&format!("watching window {hwnd:?} (thread {owner}, surface made on thread {})", GetCurrentThreadId()));
    }
}

unsafe extern "system" fn watched_proc(hwnd: *mut c_void, msg: u32, w: usize, l: isize) -> isize {
    unsafe {
        let prev = PREV_PROC.load(std::sync::atomic::Ordering::SeqCst);
        let start = Instant::now();
        if std::env::var_os("NEKO_EGL_LOG_MSGS").is_some() {
            log(&format!("msg {msg:#x} enter"));
        }
        let r = CallWindowProcW(prev, hwnd, msg, w, l);
        let took = start.elapsed();
        if took > Duration::from_millis(50) {
            log(&format!("window message {msg:#x} took {} ms", took.as_millis()));
        }
        r
    }
}

/// NEKO_EGL_TRACE=1: logs lookups, glFenceSync results and the stack of an
/// access violation (diagnosis).
fn trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("NEKO_EGL_TRACE").is_some();
        if on {
            unsafe { AddVectoredExceptionHandler(1, crash_stack) };
        }
        on
    })
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut [*mut u8; 2]) -> i32) -> *mut c_void;
    fn RtlLookupFunctionEntry(pc: u64, image_base: *mut u64, history: *mut c_void) -> *mut c_void;
    fn RtlVirtualUnwind(
        kind: u32,
        image_base: u64,
        pc: u64,
        function: *mut c_void,
        context: *mut u8,
        handler_data: *mut *mut c_void,
        establisher: *mut u64,
        pointers: *mut c_void,
    ) -> *mut c_void;
}

/// x64 CONTEXT (1232 bytes, 16-byte aligned): Rsp at 0x98, Rip at 0xf8.
#[repr(C, align(16))]
struct Context([u8; 1232]);

fn module_of(pc: u64) -> String {
    unsafe {
        let mut m = std::ptr::null_mut();
        if GetModuleHandleExW(0x4 | 0x2, pc as *const c_void, &mut m) == 0 {
            return format!("{pc:#x}");
        }
        let mut buf = [0u16; 512];
        let n = GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) as usize;
        let path = String::from_utf16_lossy(&buf[..n]);
        let name = path.rsplit('\\').next().unwrap_or("?").to_string();
        format!("{name}+{:#x}", pc - m as u64)
    }
}

unsafe extern "system" fn crash_stack(info: *mut [*mut u8; 2]) -> i32 {
    unsafe {
        let record = (*info)[0];
        let code = *(record as *const u32);
        if code != 0xC000_0005 {
            return 0; // EXCEPTION_CONTINUE_SEARCH
        }
        let mut ctx = Context([0; 1232]);
        std::ptr::copy_nonoverlapping((*info)[1], ctx.0.as_mut_ptr(), 1232);
        let info_addr = *((record as *const u64).add(5)); // ExceptionInformation[1]: the address
        let mut lines = vec![format!("access violation at {:#x}, stack:", info_addr)];
        for _ in 0..40 {
            let mut pc = u64::from_le_bytes(ctx.0[0xf8..0x100].try_into().unwrap());
            if pc == 0 {
                // A call through a null pointer: on from its return address.
                let rsp = u64::from_le_bytes(ctx.0[0x98..0xa0].try_into().unwrap());
                pc = *(rsp as *const u64);
                lines.push("  (null function pointer called)".into());
                ctx.0[0xf8..0x100].copy_from_slice(&pc.to_le_bytes());
                ctx.0[0x98..0xa0].copy_from_slice(&(rsp + 8).to_le_bytes());
                if pc == 0 {
                    break;
                }
            }
            lines.push(format!("  {}", module_of(pc)));
            let mut base = 0u64;
            let f = RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut());
            if f.is_null() {
                // A leaf: the return address is at rsp.
                let rsp = u64::from_le_bytes(ctx.0[0x98..0xa0].try_into().unwrap());
                let ret = *(rsp as *const u64);
                ctx.0[0xf8..0x100].copy_from_slice(&ret.to_le_bytes());
                ctx.0[0x98..0xa0].copy_from_slice(&(rsp + 8).to_le_bytes());
                continue;
            }
            let mut data = std::ptr::null_mut();
            let mut est = 0u64;
            RtlVirtualUnwind(0, base, pc, f, ctx.0.as_mut_ptr(), &mut data, &mut est, std::ptr::null_mut());
        }
        log(&lines.join("\n"));
        0
    }
}

static REAL_FENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "system" fn traced_fence_sync(condition: u32, flags: u32) -> *mut c_void {
    unsafe {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let f: unsafe extern "system" fn(u32, u32) -> *mut c_void =
            std::mem::transmute(REAL_FENCE.load(std::sync::atomic::Ordering::Relaxed));
        let r = f(condition, flags);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
            let get_error: unsafe extern "system" fn() -> u32 = std::mem::transmute((angle().get_proc)(c"glGetError".as_ptr()));
            let get_string: unsafe extern "system" fn(u32) -> *const c_char =
                std::mem::transmute((angle().get_proc)(c"glGetString".as_ptr()));
            let v = get_string(0x1F02);
            let v = if v.is_null() { "(none)".into() } else { CStr::from_ptr(v).to_string_lossy() };
            log(&format!("glFenceSync({condition:#x}, {flags}) = {r:?}, glGetError {:#x}, GL_VERSION {v}", get_error()));
        }
        r
    }
}
