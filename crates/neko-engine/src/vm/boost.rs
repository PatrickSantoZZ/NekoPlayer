//! Keeps Windows from slowing Android down while another program (a game)
//! is in front.
//!
//! Windows treats crosvm like any background program: normal priority, and
//! once NekoPlayer is covered by a game, Windows 11 may throttle it
//! (EcoQoS: lower clock speed) and ignores crosvm's fine timer (0.5 ms) for
//! the process that owns the window, which carries graphics and sound. The
//! graphics card is shared evenly with the game in front. Android then
//! stutters as soon as a game runs beside it.
//!
//! [`Booster`] gives every crosvm process (the broker and the device processes
//! it starts) "above normal" priority, switches Windows' throttling off for it
//! and raises its priority on the graphics card. crosvm starts its processes
//! during the first seconds, so the booster looks for new ones every second at
//! first, later rarely.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::Priority;

/// How long after the start crosvm's processes are looked for every second.
const FAST_PHASE: Duration = Duration::from_secs(60);
const FAST_INTERVAL: Duration = Duration::from_secs(1);
const SLOW_INTERVAL: Duration = Duration::from_secs(15);

/// Priority on the graphics card for a setting (Windows' GPU scheduler).
fn gpu_class(priority: Priority) -> GpuClass {
    match priority {
        Priority::Balanced => GpuClass::AboveNormal,
        Priority::Game => GpuClass::High,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GpuClass {
    AboveNormal,
    High,
}

/// Raises crosvm's processes while it runs; stops when dropped.
pub(crate) struct Booster {
    stop: Arc<AtomicBool>,
}

impl Booster {
    /// Starts looking after the crosvm broker `broker` and its child processes.
    /// `log` gets one line per process (diagnostic logs only).
    pub(crate) fn start(broker: u32, priority: Priority, log: Option<std::path::PathBuf>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let gpu = gpu_class(priority);
        let _ = thread::Builder::new()
            .name("neko-boost".into())
            .spawn(move || run(broker, gpu, &flag, log));
        Self { stop }
    }
}

impl Drop for Booster {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(broker: u32, gpu: GpuClass, stop: &AtomicBool, log: Option<std::path::PathBuf>) {
    let started = Instant::now();
    let mut done: Vec<u32> = Vec::new();
    let mut lines = String::new();
    while !stop.load(Ordering::Relaxed) {
        let tree = sys::process_tree(broker);
        if tree.is_empty() {
            break; // crosvm has ended
        }
        for pid in tree {
            if !done.contains(&pid) {
                done.push(pid);
                lines.push_str(&format!("{pid}: {}\n", sys::boost(pid, gpu)));
            }
        }
        if let Some(log) = &log {
            let _ = std::fs::write(log, &lines);
        }
        let wait = if started.elapsed() < FAST_PHASE { FAST_INTERVAL } else { SLOW_INTERVAL };
        // Sleep in short steps so a stop is noticed quickly.
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Switches Windows' throttling off for NekoPlayer's own process (the player
/// window forwards keys and shows the picture's frame).
pub fn unthrottle_self() {
    sys::unthrottle_self();
}

#[cfg(windows)]
mod sys {
    use windows_sys::Wdk::Graphics::Direct3D::{
        D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
        D3DKMTSetProcessSchedulingPriorityClass,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, OpenProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
        ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
    };

    use super::GpuClass;

    const CROSVM_EXE: &str = "crosvm.exe";

    /// `broker` and all crosvm processes below it (empty once it has ended).
    pub(super) fn process_tree(broker: u32) -> Vec<u32> {
        let processes = snapshot();
        let is_crosvm = |pid: u32| processes.iter().any(|(p, _, name)| *p == pid && name.eq_ignore_ascii_case(CROSVM_EXE));
        if !is_crosvm(broker) {
            return Vec::new();
        }
        let mut tree = vec![broker];
        let mut i = 0;
        while i < tree.len() {
            let parent = tree[i];
            for (pid, ppid, name) in &processes {
                if *ppid == parent && name.eq_ignore_ascii_case(CROSVM_EXE) && !tree.contains(pid) {
                    tree.push(*pid);
                }
            }
            i += 1;
        }
        tree
    }

    /// (pid, parent pid, exe name) of every process.
    fn snapshot() -> Vec<(u32, u32, String)> {
        let mut out = Vec::new();
        // SAFETY: the snapshot handle is closed below; the entry has its size set.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return out;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
            while ok {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                out.push((
                    entry.th32ProcessID,
                    entry.th32ParentProcessID,
                    String::from_utf16_lossy(&entry.szExeFile[..len]),
                ));
                ok = Process32NextW(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        out
    }

    /// Raises one process; returns what worked, for the log.
    pub(super) fn boost(pid: u32, gpu: GpuClass) -> String {
        // SAFETY: the handle is checked and closed below.
        unsafe {
            let handle = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return format!("could not open: {}", std::io::Error::last_os_error());
            }
            let priority = SetPriorityClass(handle, ABOVE_NORMAL_PRIORITY_CLASS) != 0;
            let throttling = unthrottle(handle);
            let class = match gpu {
                GpuClass::AboveNormal => D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL,
                GpuClass::High => D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
            };
            let gpu_status = D3DKMTSetProcessSchedulingPriorityClass(handle, class);
            CloseHandle(handle);
            format!(
                "priority above normal {}, throttling off {}, gpu {:?} {}",
                ok(priority),
                ok(throttling),
                gpu,
                if gpu_status == 0 { "ok".to_owned() } else { format!("failed (0x{:08x})", gpu_status as u32) }
            )
        }
    }

    fn ok(done: bool) -> &'static str {
        if done { "ok" } else { "failed" }
    }

    /// Windows may neither lower the clock speed (EcoQoS) nor ignore the
    /// process's timer resolution when its window is covered.
    unsafe fn unthrottle(handle: HANDLE) -> bool {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            // Take control of both kinds and switch them off (state bits 0).
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        // SAFETY: valid process handle; the state lives for the call.
        unsafe {
            SetProcessInformation(
                handle,
                ProcessPowerThrottling,
                (&raw const state).cast(),
                std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            ) != 0
        }
    }

    pub(super) fn unthrottle_self() {
        // SAFETY: the pseudo handle of the own process needs no closing.
        unsafe {
            unthrottle(GetCurrentProcess());
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::GpuClass;

    pub(super) fn process_tree(_broker: u32) -> Vec<u32> {
        Vec::new()
    }

    pub(super) fn boost(_pid: u32, _gpu: GpuClass) -> String {
        String::new()
    }

    pub(super) fn unthrottle_self() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stronger_gpu_priority_only_for_high_performance() {
        assert_eq!(gpu_class(Priority::Balanced), GpuClass::AboveNormal);
        assert_eq!(gpu_class(Priority::Game), GpuClass::High);
    }
}
