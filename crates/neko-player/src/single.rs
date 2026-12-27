//! Only one NekoPlayer per instance: two players would fight over the same
//! Android. A second start of an instance brings its window to the front and
//! exits; other instances run side by side, each in its own process.
//!
//! The lock is a named mutex that Windows removes when the process ends, also
//! after a crash, so no lock file is left behind. Its name comes from the
//! NekoPlayer folder and the instance, so copies in different folders still
//! run side by side.

use std::path::Path;

/// Text every player window title ends with (see `sync_window_title`).
pub const TITLE_SUFFIX: &str = " – NekoPlayer";

/// Takes the lock for instance `id` of the NekoPlayer in `root`. Returns
/// `false` if it already runs; its window (title starting with `title`, if
/// known) has then been brought to the front.
#[cfg(windows)]
pub fn acquire(root: &Path, id: &str, title: Option<&str>) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = mutex_name(root, id).encode_utf16().chain([0]).collect();
    // SAFETY: valid null-terminated name; the handle is kept open for the whole
    // process on purpose (Windows releases it when NekoPlayer ends).
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: plain Win32 call, directly after CreateMutexW.
    let already_running = !handle.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already_running {
        bring_other_to_front(title);
    }
    !already_running
}

#[cfg(not(windows))]
pub fn acquire(_root: &Path, _id: &str, _title: Option<&str>) -> bool {
    true
}

/// Whether instance `id` runs (its lock exists).
#[cfg(windows)]
pub fn running(root: &Path, id: &str) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name: Vec<u16> = mutex_name(root, id).encode_utf16().chain([0]).collect();
    // SAFETY: valid null-terminated name; the handle is closed at once.
    unsafe {
        let handle = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

#[cfg(not(windows))]
pub fn running(_root: &Path, _id: &str) -> bool {
    false
}

/// `Local\NekoPlayer-<hash of the folder>` for the first instance, plus
/// `-<id>` for the others; the folder is compared case-insensitively.
fn mutex_name(root: &Path, id: &str) -> String {
    let folder = root.to_string_lossy().to_lowercase();
    // FNV-1a: stable across Rust versions (unlike the std hasher).
    let hash = folder.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    match id {
        crate::settings::DEFAULT_INSTANCE => format!("Local\\NekoPlayer-{hash:016x}"),
        _ => format!("Local\\NekoPlayer-{hash:016x}-{id}"),
    }
}

/// Restores and focuses the other NekoPlayer's window (the one whose title
/// starts with `title`, if given).
#[cfg(windows)]
fn bring_other_to_front(title: Option<&str>) {
    thread_local!(static WANTED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) });
    WANTED.with(|w| *w.borrow_mut() = title.map(str::to_owned));
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, InternalGetWindowText, IsIconic, IsWindowVisible, SW_RESTORE,
        SetForegroundWindow, ShowWindow,
    };

    unsafe extern "system" fn visit(hwnd: HWND, _data: LPARAM) -> i32 {
        let mut pid = 0u32;
        // SAFETY: plain Win32 calls during enumeration; the buffer length matches.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == std::process::id() || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut buf = [0u16; 256];
        let len = unsafe { InternalGetWindowText(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        let wanted = WANTED.with(|w| w.borrow().clone());
        if !title.ends_with(TITLE_SUFFIX) || wanted.is_some_and(|t| !title.starts_with(&t)) || !same_exe(pid) {
            return 1;
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
        0 // found: stop
    }
    // SAFETY: the callback only runs during this call.
    unsafe { EnumWindows(Some(visit), 0) };
}

/// Process `pid` runs the same NekoPlayer.exe as this one.
#[cfg(windows)]
fn same_exe(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let Ok(own) = std::env::current_exe() else { return false };
    // SAFETY: plain Win32 calls; the buffer length is passed along and the handle closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0;
        CloseHandle(process);
        ok && String::from_utf16_lossy(&buf[..len as usize]).eq_ignore_ascii_case(&own.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_depends_on_folder_not_on_case() {
        let a = mutex_name(Path::new(r"D:\NekoPlayer\dist"), "main");
        assert_eq!(a, mutex_name(Path::new(r"d:\nekoplayer\DIST"), "main"));
        assert_ne!(a, mutex_name(Path::new(r"E:\Games\NekoPlayer"), "main"));
        assert!(a.starts_with("Local\\NekoPlayer-"));
        let b = mutex_name(Path::new(r"D:\NekoPlayer\dist"), "instance-2");
        assert_eq!(b, format!("{a}-instance-2"));
    }
}
