//! The few bionic functions the bridge uses itself.

use std::ffi::{c_char, c_int, c_void};

pub const PROT_RW: c_int = 3;
pub const PROT_RWX: c_int = 7;
pub const MAP_PRIVATE: c_int = 0x02;
pub const MAP_FIXED: c_int = 0x10;
pub const MAP_ANONYMOUS: c_int = 0x20;
pub const RTLD_NOW: c_int = 2;

#[repr(C)]
pub struct DlPhdrInfo {
    pub addr: u64,
    pub name: *const c_char,
    pub phdr: *const u8,
    pub phnum: u16,
}

unsafe extern "C" {
    #[link_name = "mmap"]
    fn libc_mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    pub fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    pub fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    pub fn dlerror() -> *const c_char;
    pub fn dl_iterate_phdr(cb: unsafe extern "C" fn(*mut DlPhdrInfo, usize, *mut c_void) -> c_int, data: *mut c_void) -> c_int;
    pub fn abort() -> !;
    fn __errno() -> *mut c_int;
}

/// mmap with the error as Err(errno).
pub fn mmap(addr: u64, len: u64, prot: c_int, flags: c_int, fd: c_int, off: u64) -> Result<u64, i32> {
    let p = unsafe { libc_mmap(addr as *mut c_void, len as usize, prot, flags, fd, off as i64) };
    if p as isize == -1 { Err(unsafe { *__errno() }) } else { Ok(p as u64) }
}
