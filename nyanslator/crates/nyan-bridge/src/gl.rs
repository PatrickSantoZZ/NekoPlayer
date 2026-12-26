//! GL buffer uploads of ARM code.
//!
//! Shadow maps (on unless debug.nyanslator.gl_shadow_maps=0): Unity feeds
//! dynamic vertex data through glMapBufferRange with WRITE |
//! INVALIDATE_RANGE | FLUSH_EXPLICIT | UNSYNCHRONIZED, then
//! glFlushMappedBufferRange and glUnmapBuffer. In the emulator's GL driver
//! glUnmapBuffer waits for an answer from the host (it returns a value): a
//! round trip per buffer, 70-260 us each, hundreds of times a second, all on
//! the render thread. For write-only maps that invalidate (the old contents
//! are undefined, so nothing needs reading back) the mapping is ours: ARM
//! code gets a buffer of this module, flushes are noted, and the unmap
//! uploads the flushed ranges (all of it without FLUSH_EXPLICIT) with
//! glBufferSubData, which needs no answer. Other maps go to the driver.
//! Unity keeps several buffers mapped at once through one target
//! (GL_COPY_WRITE_BUFFER, rebinding in between), so mappings belong to
//! buffer objects: the bindings are followed through glBindBuffer,
//! glBindBufferBase / Range and glDeleteBuffers (per thread, where a GL
//! context is current). GL_ELEMENT_ARRAY_BUFFER is left to the driver: its
//! binding belongs to the vertex array object.
//!
//! Statistics (debug.nyanslator.glstats=1 before the app starts): counts,
//! times and bytes of these calls and the access flags of the maps, every
//! 15 s in logcat.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use nyan_core::interp::Cpu;

use crate::log;
use crate::thunks::Special;

fn stats_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::prop_value("debug.nyanslator.glstats").as_deref() == Some("1"))
}

fn shadow_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::prop_value("debug.nyanslator.gl_shadow_maps").as_deref() != Some("0"))
}

const MAP: usize = 0;
const UNMAP: usize = 1;
const FLUSH: usize = 2;
const DATA: usize = 3;
const SUB: usize = 4;
const BIND: usize = 5;
const BIND_BASE: usize = 6;
const BIND_RANGE: usize = 7;
const DELETE: usize = 8;
const NAMES: [&str; 9] = [
    "glMapBufferRange",
    "glUnmapBuffer",
    "glFlushMappedBufferRange",
    "glBufferData",
    "glBufferSubData",
    "glBindBuffer",
    "glBindBufferBase",
    "glBindBufferRange",
    "glDeleteBuffers",
];
const ELEMENT_ARRAY_BUFFER: u64 = 0x8893;

const MAP_READ: u64 = 0x1;
const MAP_WRITE: u64 = 0x2;
const MAP_INVALIDATE_RANGE: u64 = 0x4;
const MAP_INVALIDATE_BUFFER: u64 = 0x8;
const MAP_FLUSH_EXPLICIT: u64 = 0x10;

static CALLS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static NANOS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static BYTES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
/// Maps by access flags (low 6 bits).
static FLAGS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// Maps by length: < 1 KiB, < 16 KiB, < 64 KiB, < 256 KiB, more.
static SIZES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Developer aid (debug.nyanslator.gltrace=1): the first calls, one line each.
fn trace(what: &str) {
    static ON: OnceLock<bool> = OnceLock::new();
    static LEFT: AtomicU64 = AtomicU64::new(80);
    if *ON.get_or_init(|| crate::prop_value("debug.nyanslator.gltrace").as_deref() == Some("1"))
        && LEFT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok()
    {
        unsafe extern "C" {
            fn gettid() -> i32;
        }
        log::info(&format!("gltrace tid {}: {what}", unsafe { gettid() }));
    }
}

/// Maps served by shadow buffers.
static SHADOWED: AtomicU64 = AtomicU64::new(0);

fn real(i: usize) -> u64 {
    static ADDRS: OnceLock<[u64; 9]> = OnceLock::new();
    ADDRS.get_or_init(|| {
        unsafe extern "C" {
            fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        let h = unsafe { dlopen(c"libGLESv2.so".as_ptr(), 2) };
        let mut a = [0u64; 9];
        for (k, name) in NAMES.iter().enumerate() {
            let c = std::ffi::CString::new(*name).unwrap();
            a[k] = if h.is_null() { 0 } else { unsafe { dlsym(h, c.as_ptr()) as u64 } };
        }
        if stats_on() {
            start_reports();
        }
        a
    })[i]
}

/// Calls the driver's function `i` with x0..x7 of `cpu` (result in x0).
fn call(i: usize, cpu: &mut Cpu, bytes: u64) {
    let mut x = [0u64; 8];
    x.copy_from_slice(&cpu.x[..8]);
    cpu.x[0] = call_with(i, &x, bytes);
}

fn call_with(i: usize, x: &[u64; 8], bytes: u64) -> u64 {
    let f = real(i);
    let t = stats_on().then(Instant::now);
    let r = unsafe { crate::abi::call_host(f, x, &[0; 8], 0, 0) }.rax;
    if let Some(t) = t {
        count(i, t, bytes);
    }
    r
}

fn count(i: usize, t: Instant, bytes: u64) {
    NANOS[i].fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    CALLS[i].fetch_add(1, Ordering::Relaxed);
    BYTES[i].fetch_add(bytes, Ordering::Relaxed);
}

/// A write-only mapping served by this module (per thread: a GL context
/// is current on one thread; per target).
struct Shadow {
    buf: Vec<u8>,
    /// Where in `buf` the mapping starts (64-byte aligned, like a driver's).
    start: usize,
    offset: u64,
    length: u64,
    access: u64,
    /// Flushed ranges, relative to the mapping.
    flushed: Vec<(u64, u64)>,
    active: bool,
}

#[derive(Default)]
struct State {
    /// Buffer bound to each target, as ARM code bound them.
    bound: HashMap<u64, u64>,
    /// Mappings by buffer object.
    shadows: HashMap<u64, Shadow>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn bind(cpu: &mut Cpu, _: u32) {
    // (target, buffer)
    let (target, buffer) = (cpu.x[0] as u32 as u64, cpu.x[1] as u32 as u64);
    STATE.with(|s| s.borrow_mut().bound.insert(target, buffer));
    call(BIND, cpu, 0);
}

fn bind_base(cpu: &mut Cpu, _: u32) {
    // (target, index, buffer): also the target's general binding
    let (target, buffer) = (cpu.x[0] as u32 as u64, cpu.x[2] as u32 as u64);
    STATE.with(|s| s.borrow_mut().bound.insert(target, buffer));
    call(BIND_BASE, cpu, 0);
}

fn bind_range(cpu: &mut Cpu, _: u32) {
    // (target, index, buffer, offset, size)
    let (target, buffer) = (cpu.x[0] as u32 as u64, cpu.x[2] as u32 as u64);
    STATE.with(|s| s.borrow_mut().bound.insert(target, buffer));
    call(BIND_RANGE, cpu, 0);
}

fn delete(cpu: &mut Cpu, _: u32) {
    // (n, buffers): deleted buffers are unbound everywhere and unmapped
    let (n, p) = (cpu.x[0] as u32 as usize, cpu.x[1]);
    if p != 0 && n < 1 << 20 {
        let names = unsafe { std::slice::from_raw_parts(p as *const u32, n) };
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            for &b in names {
                let b = b as u64;
                if b == 0 {
                    continue;
                }
                s.shadows.remove(&b);
                for v in s.bound.values_mut() {
                    if *v == b {
                        *v = 0;
                    }
                }
            }
        });
    }
    call(DELETE, cpu, 0);
}

/// The buffer bound to `target` if this module knows it (and maps on that
/// target may be shadowed).
fn bound(s: &State, target: u64) -> Option<u64> {
    if target == ELEMENT_ARRAY_BUFFER {
        return None;
    }
    s.bound.get(&target).copied().filter(|&b| b != 0)
}

fn map(cpu: &mut Cpu, _: u32) {
    // (target, offset, length, access)
    let (target, offset, len, access) = (cpu.x[0] as u32 as u64, cpu.x[1], cpu.x[2], cpu.x[3]);
    trace(&format!("map target {target:#x} offset {offset} length {len} access {access:#x}"));
    if stats_on() {
        FLAGS[(access & 63) as usize].fetch_add(1, Ordering::Relaxed);
        let b = match len {
            0..1024 => 0,
            1024..16384 => 1,
            16384..65536 => 2,
            65536..262144 => 3,
            _ => 4,
        };
        SIZES[b].fetch_add(1, Ordering::Relaxed);
    }
    let ours = shadow_on()
        && access & MAP_READ == 0
        && access & MAP_WRITE != 0
        && access & (MAP_INVALIDATE_RANGE | MAP_INVALIDATE_BUFFER) != 0
        && len > 0
        && len < 1 << 30;
    let buffer = if ours { STATE.with(|s| bound(&s.borrow(), target)) } else { None };
    if let Some(buffer) = buffer {
        let t = stats_on().then(Instant::now);
        let p = STATE.with(|s| {
            let mut s = s.borrow_mut();
            let sh = s.shadows.entry(buffer).or_insert_with(|| Shadow {
                buf: Vec::new(),
                start: 0,
                offset: 0,
                length: 0,
                access: 0,
                flushed: Vec::new(),
                active: false,
            });
            if sh.buf.len() < len as usize + 64 {
                sh.buf.resize(len as usize + 64, 0);
            }
            let base = sh.buf.as_ptr() as usize;
            sh.start = ((base + 63) & !63) - base;
            sh.offset = offset;
            sh.length = len;
            sh.access = access;
            sh.flushed.clear();
            sh.active = true;
            sh.buf.as_ptr() as u64 + sh.start as u64
        });
        if let Some(t) = t {
            SHADOWED.fetch_add(1, Ordering::Relaxed);
            count(MAP, t, len);
        }
        cpu.x[0] = p;
        return;
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(b) = bound(&s, target) {
            if let Some(sh) = s.shadows.get_mut(&b) {
                sh.active = false;
            }
        }
    });
    call(MAP, cpu, len);
}

fn flush(cpu: &mut Cpu, _: u32) {
    // (target, offset, length), relative to the mapping
    let (target, offset, len) = (cpu.x[0] as u32 as u64, cpu.x[1], cpu.x[2]);
    trace(&format!("flush target {target:#x} offset {offset} length {len} (x3 {:#x})", cpu.x[3]));
    let noted = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(b) = bound(&s, target) else { return false };
        match s.shadows.get_mut(&b) {
            Some(sh) if sh.active => {
                if offset < sh.length {
                    sh.flushed.push((offset, len.min(sh.length - offset)));
                }
                true
            }
            _ => false,
        }
    });
    if !noted {
        call(FLUSH, cpu, len);
    }
}

fn unmap(cpu: &mut Cpu, _: u32) {
    let target = cpu.x[0] as u32 as u64;
    trace(&format!("unmap target {target:#x}"));
    let t = stats_on().then(Instant::now);
    let done = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(b) = bound(&s, target) else { return false };
        let Some(sh) = s.shadows.get_mut(&b) else { return false };
        if !sh.active {
            return false;
        }
        sh.active = false;
        let whole = [(0, sh.length)];
        let ranges: &[(u64, u64)] = if sh.access & MAP_FLUSH_EXPLICIT != 0 { &sh.flushed } else { &whole };
        let mut bytes = 0;
        for &(off, len) in ranges {
            if len == 0 {
                continue;
            }
            let mut x = [0u64; 8];
            x[0] = target;
            x[1] = sh.offset + off;
            x[2] = len;
            x[3] = sh.buf.as_ptr() as u64 + sh.start as u64 + off;
            call_with(SUB, &x, len);
            bytes += len;
        }
        if let Some(t) = t {
            count(UNMAP, t, bytes);
        }
        true
    });
    if done {
        cpu.x[0] = 1; // GL_TRUE
        return;
    }
    call(UNMAP, cpu, 0);
}

fn data(cpu: &mut Cpu, _: u32) {
    // (target, size, data, usage)
    let size = cpu.x[1];
    call(DATA, cpu, size);
}

fn sub(cpu: &mut Cpu, _: u32) {
    // (target, offset, size, data)
    let size = cpu.x[2];
    call(SUB, cpu, size);
}

/// The wrapper for GL function `name`, if this module handles it.
pub fn special(name: &str) -> Option<Special> {
    let shadow = shadow_on();
    let stats = stats_on();
    Some(match name {
        "glMapBufferRange" | "glMapBufferRangeEXT" if shadow || stats => map,
        "glUnmapBuffer" | "glUnmapBufferOES" if shadow || stats => unmap,
        "glFlushMappedBufferRange" | "glFlushMappedBufferRangeEXT" if shadow || stats => flush,
        "glBufferData" if stats => data,
        "glBufferSubData" if stats => sub,
        "glBindBuffer" if shadow => bind,
        "glBindBufferBase" if shadow => bind_base,
        "glBindBufferRange" if shadow => bind_range,
        "glDeleteBuffers" if shadow => delete,
        _ => return None,
    })
}

/// The thunk eglGetProcAddress hands out for `name`, if this module wraps
/// it (one per name).
pub fn proc_thunk(name: &CStr) -> Option<u64> {
    let name = name.to_str().ok()?;
    let f = special(name)?;
    static MADE: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
    let mut made = MADE.lock().unwrap();
    let made = made.get_or_insert_with(HashMap::new);
    Some(*made.entry(name.to_owned()).or_insert_with(|| crate::thunks::special(name, f, 0)))
}

fn start_reports() {
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(15));
            let mut parts = Vec::new();
            for i in 0..5 {
                let c = CALLS[i].swap(0, Ordering::Relaxed);
                let ns = NANOS[i].swap(0, Ordering::Relaxed);
                let b = BYTES[i].swap(0, Ordering::Relaxed);
                if c > 0 {
                    parts.push(format!(
                        "{} {}/s, {:.1} us each, {:.1} ms/s, {} KiB/s",
                        NAMES[i],
                        c / 15,
                        ns as f64 / c as f64 / 1000.0,
                        ns as f64 / 15.0 / 1e6,
                        b / 15 / 1024
                    ));
                }
            }
            log::info(&format!("glstats (last 15 s): {}", parts.join("; ")));
            let flags: Vec<String> = (0..64)
                .filter_map(|k| {
                    let c = FLAGS[k].swap(0, Ordering::Relaxed);
                    (c > 0).then(|| format!("{k:#04x}: {c}"))
                })
                .collect();
            let sizes: Vec<u64> = SIZES.iter().map(|s| s.swap(0, Ordering::Relaxed)).collect();
            log::info(&format!(
                "glstats: map access flags {} ; shadowed {} ; map sizes <1K {} <16K {} <64K {} <256K {} more {}",
                flags.join(", "),
                SHADOWED.swap(0, Ordering::Relaxed),
                sizes[0],
                sizes[1],
                sizes[2],
                sizes[3],
                sizes[4]
            ));
        }
    });
}
