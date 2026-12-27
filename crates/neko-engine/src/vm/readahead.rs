//! Boot readahead: makes the first start after a PC restart faster.
//!
//! After a restart Windows has nothing of Android's disk images in its file
//! cache. Android's boot then reads thousands of scattered pieces, and on a
//! hard disk every piece costs a head move (~10 ms). Windows itself (prefetch)
//! and Android (boot readahead) solve this the same way: remember which parts
//! a boot reads, and read them ahead in one sorted sweep with large reads. The
//! guest's own reads then come from Windows' file cache.
//!
//! - Recording: crosvm writes every guest disk read to `vm\readahead-trace\`
//!   (`CROSVM_DISK_TRACE`, crosvm patch 0008). Once Android is set up,
//!   [`finish_recording`] keeps the reads up to that moment, merged and sorted,
//!   as `vm\readahead.txt`. Recorded again when the list is missing, older
//!   than [`REFRESH_AFTER`] (apps and Android change) or made for another
//!   Android image.
//! - Each start: [`start`] reads crosvm's programs and libraries and the
//!   kernel at once (they are loaded first), then the listed parts of the disk
//!   images on a background thread while Android boots.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// The list in the instance's `vm` folder.
const LIST: &str = "readahead.txt";
/// crosvm's read records of the running start (all disks, see crosvm patch 0008).
const TRACE_DIR: &str = "readahead-trace";
/// Requests to crosvm's disks (crosvm patch 0012).
const CONTROL_DIR: &str = "disk-control";
/// One list per app: what it read when it started (see [`AppReadahead`]).
const APPS_DIR: &str = "app-readahead";
/// The app started last, read ahead right after the next boot.
const LAST_APP: &str = "last";
/// How long after an app's start its reads are recorded.
const APP_WINDOW: Duration = Duration::from_secs(120);
const LIST_HEADER: &str = "# NekoPlayer boot readahead 1";
/// A list older than this is recorded again.
const REFRESH_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);
/// An app's list older than this is recorded again at its next start (it is
/// still read ahead then): apps update often, and a stale list misses most of
/// what the app reads (Chrome: 313 pieces left of 1,306, "not responding"
/// right after a boot).
const APP_REFRESH_AFTER: Duration = Duration::from_secs(24 * 3600);
/// How long crosvm records (it stops by itself after this, or at 256 MB).
const TRACE_SECS: u64 = 3 * 3600;
/// Pieces closer than this are read as one: reading the gap costs less than
/// moving the disk head (~10 ms ≈ 1.5 MB at hard disk speed; kept smaller so
/// the list does not grow much).
const MERGE_GAP: u64 = 256 * 1024;
/// Size of one read.
const CHUNK: usize = 1024 * 1024;

/// How the readahead runs (developer switch `NEKO_READAHEAD` for measurements).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// No readahead.
    Off,
    /// Disk image parts on a background thread while Android boots (default).
    Parallel,
    /// Everything before crosvm starts.
    Wait,
}

impl Mode {
    pub(crate) fn from_env() -> Self {
        match std::env::var("NEKO_READAHEAD").as_deref() {
            Ok("off") => Self::Off,
            Ok("wait") => Self::Wait,
            _ => Self::Parallel,
        }
    }
}

/// What the readahead did, for `vm\last-boot.txt`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Report {
    pub bytes: u64,
    pub took: Duration,
    pub done: bool,
}

pub(crate) type SharedReport = Arc<Mutex<Report>>;

/// Identity of the Android image the list was made for (size and date of
/// `system.img`): another image reads other places.
fn image_stamp(image_dir: &Path) -> String {
    let Ok(meta) = fs::metadata(image_dir.join("system.img")) else { return String::new() };
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    format!("{}-{modified}", meta.len())
}

/// The boot list is missing, old or made for another Android image.
pub(crate) fn boot_list_due(vm_dir: &Path, image_dir: &Path) -> bool {
    let list = vm_dir.join(LIST);
    let fresh = fs::metadata(&list)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < REFRESH_AFTER);
    let same_image = parse(&fs::read_to_string(&list).unwrap_or_default())
        .is_some_and(|l| l.stamp == image_stamp(image_dir));
    let forced = std::env::var_os("NEKO_READAHEAD_RECORD").is_some();
    !(fresh && same_image) || forced
}

/// The folder crosvm records this start's disk reads into (emptied first).
pub(crate) fn prepare_trace(vm_dir: &Path) -> io::Result<PathBuf> {
    let dir = vm_dir.join(TRACE_DIR);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The folder for requests to crosvm's disks (left-over requests removed).
pub(crate) fn prepare_control(vm_dir: &Path) -> io::Result<PathBuf> {
    let dir = vm_dir.join(CONTROL_DIR);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Environment for crosvm while recording.
pub(crate) fn recording_env(dir: &Path) -> [(&'static str, std::ffi::OsString); 2] {
    [("CROSVM_DISK_TRACE", dir.into()), ("CROSVM_DISK_TRACE_SECS", TRACE_SECS.to_string().into())]
}

/// Turns the recording into the list: the reads of the first `until` of the
/// boot (from crosvm's start to "Android is set up"), per disk image in the
/// order the boot first touched it.
pub(crate) fn finish_recording(vm_dir: &Path, image_dir: &Path, until: Duration) -> io::Result<()> {
    let list = slice_trace(&vm_dir.join(TRACE_DIR), 0, until.as_millis() as u64, image_stamp(image_dir))?;
    fs::write(vm_dir.join(LIST), list.to_text())
}

/// The reads between `from_ms` and `to_ms` (since crosvm's start) of all disks,
/// per disk image in the order they were first touched.
fn slice_trace(dir: &Path, from_ms: u64, to_ms: u64, stamp: String) -> io::Result<List> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".reads")) else {
            continue;
        };
        let (first, ranges) = parse_trace_window(&fs::read_to_string(&path)?, from_ms, to_ms);
        if !ranges.is_empty() {
            files.push((first, name.to_owned(), ranges));
        }
    }
    files.sort_by_key(|(first, ..)| *first);
    Ok(List { stamp, files: files.into_iter().map(|(_, name, ranges)| (name, ranges)).collect() })
}

/// (ms of the first read, merged pieces) of one crosvm record, up to `until_ms`.
#[cfg(test)]
fn parse_trace(text: &str, until_ms: u64) -> (u64, Vec<(u64, u64)>) {
    parse_trace_window(text, 0, until_ms)
}

/// (ms of the first read, merged pieces) of the reads between `from_ms` and
/// `to_ms` in one crosvm record (other kinds of lines are skipped).
fn parse_trace_window(text: &str, from_ms: u64, to_ms: u64) -> (u64, Vec<(u64, u64)>) {
    let mut first = u64::MAX;
    let mut pieces = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(ms)), Some(Ok(offset)), Some(Ok(len))) = (parts.next(), parts.next(), parts.next()) else {
            continue; // the last line may be cut off
        };
        if (from_ms..=to_ms).contains(&ms) && len > 0 {
            first = first.min(ms);
            pieces.push((offset, len));
        }
    }
    (first, merge(pieces))
}

/// Sorts pieces by offset and joins overlapping or close ones (gap ≤ [`MERGE_GAP`]).
fn merge(mut pieces: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    pieces.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (offset, len) in pieces {
        match out.last_mut() {
            Some((start, size)) if offset <= *start + *size + MERGE_GAP => {
                *size = (*size).max(offset + len - *start);
            }
            _ => out.push((offset, len)),
        }
    }
    out
}

struct List {
    stamp: String,
    /// Image file name ("system.img", "userdata.img", ...) and its pieces.
    files: Vec<(String, Vec<(u64, u64)>)>,
}

impl List {
    fn to_text(&self) -> String {
        let mut text = format!("{LIST_HEADER}\nstamp {}\n", self.stamp);
        for (name, ranges) in &self.files {
            text.push_str(&format!("file {name}\n"));
            for (offset, len) in ranges {
                text.push_str(&format!("{offset} {len}\n"));
            }
        }
        text
    }
}

fn parse(text: &str) -> Option<List> {
    let mut lines = text.lines();
    if lines.next()? != LIST_HEADER {
        return None;
    }
    let stamp = lines.next()?.strip_prefix("stamp ")?.to_owned();
    let mut files: Vec<(String, Vec<(u64, u64)>)> = Vec::new();
    for line in lines {
        if let Some(name) = line.strip_prefix("file ") {
            files.push((name.to_owned(), Vec::new()));
        } else if let (Some((_, ranges)), Some((offset, len))) = (files.last_mut(), line.split_once(' ')) {
            ranges.push((offset.parse().ok()?, len.parse().ok()?));
        }
    }
    Some(List { stamp, files })
}

/// Reads ahead for this start. `programs` are read whole at once (crosvm and
/// its libraries, the kernel: they are needed first); the listed disk image
/// parts follow, on a background thread unless `mode` is [`Mode::Wait`]; then
/// `then` runs (the app read-ahead: one sorted sweep after the other).
/// Image file names are looked up in `vm_dir`, then `image_dir`.
pub(crate) fn start(
    mode: Mode,
    held: Arc<HeldFiles>,
    vm_dir: &Path,
    image_dir: &Path,
    programs: &[PathBuf],
) -> SharedReport {
    let report = SharedReport::default();
    if mode == Mode::Off {
        return report;
    }
    let started = Instant::now();
    let programs_bytes: u64 = programs.iter().map(|p| read_whole(p)).sum();
    let images: Vec<(PathBuf, Vec<(u64, u64)>)> = fs::read_to_string(vm_dir.join(LIST))
        .ok()
        .and_then(|t| parse(&t))
        .filter(|l| l.stamp == image_stamp(image_dir))
        .map(|l| {
            l.files
                .into_iter()
                .filter_map(|(name, ranges)| {
                    let path = [vm_dir.join(&name), image_dir.join(&name)].into_iter().find(|p| p.is_file())?;
                    Some((path, ranges))
                })
                .collect()
        })
        .unwrap_or_default();
    let work = {
        let report = report.clone();
        move || {
            let bytes = programs_bytes + images.iter().map(|(path, ranges)| read_ranges(&held, path, ranges)).sum::<u64>();
            *report.lock().unwrap_or_else(|e| e.into_inner()) = Report { bytes, took: started.elapsed(), done: true };
        }
    };
    if mode == Mode::Wait {
        work();
    } else {
        let _ = thread::Builder::new().name("neko-readahead".into()).spawn(work);
    }
    report
}

/// Read handles of sparse disk images (the data disk), kept open while the VM
/// runs. Windows drops its whole file cache of a sparse file whenever a second
/// handle to it is closed, even one that only read (measured 2026-12-26: a
/// warm 256 MB re-read went from 0.1 s to 4 s after another handle closed;
/// writes through one open handle keep the cache). A handle per read-ahead
/// emptied the cache of Android's whole data disk each time, so apps read it
/// back from the hard disk page by page (Chrome: 3,488 page faults, "not
/// responding"). Other files get a handle per use as before.
#[derive(Default)]
pub(crate) struct HeldFiles(Mutex<HashMap<PathBuf, Arc<File>>>);

impl HeldFiles {
    /// A handle to read `path`: the held one for a sparse file.
    fn open(&self, path: &Path) -> Option<Arc<File>> {
        if !is_sparse(path) {
            return File::open(path).ok().map(Arc::new);
        }
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = held.get(path) {
            return Some(file.clone());
        }
        let file = Arc::new(File::open(path).ok()?);
        held.insert(path.to_path_buf(), file.clone());
        Some(file)
    }

    /// Closes the held handles (once crosvm has ended: a close empties the
    /// file's cache, and nothing reads the image any more).
    pub(crate) fn release(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(windows)]
fn is_sparse(path: &Path) -> bool {
    const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
    fs::metadata(path).is_ok_and(|m| std::os::windows::fs::MetadataExt::file_attributes(&m) & FILE_ATTRIBUTE_SPARSE_FILE != 0)
}

#[cfg(not(windows))]
fn is_sparse(_path: &Path) -> bool {
    false
}

/// Reads a file to the end (into Windows' file cache); returns the bytes read.
fn read_whole(path: &Path) -> u64 {
    let Ok(mut file) = File::open(path) else { return 0 };
    let mut buf = vec![0; CHUNK];
    let mut total = 0;
    while let Ok(n) = file.read(&mut buf) {
        if n == 0 {
            break;
        }
        total += n as u64;
    }
    total
}

/// Reads the given pieces of a file, in order; returns the bytes read.
fn read_ranges(held: &HeldFiles, path: &Path, ranges: &[(u64, u64)]) -> u64 {
    let Some(file) = held.open(path) else { return 0 };
    let mut buf = vec![0; CHUNK];
    let mut total = 0;
    for &(offset, len) in ranges {
        let mut done = 0;
        while done < len {
            let want = (len - done).min(CHUNK as u64) as usize;
            match read_at(&file, &mut buf[..want], offset + done) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    done += n as u64;
                    total += n as u64;
                }
            }
        }
    }
    total
}

/// Read-ahead for apps: what an app read in the first [`APP_WINDOW`] after it
/// started is kept as `vm\app-readahead\<package>.txt` (recorded the first
/// time and again when older than [`REFRESH_AFTER`]). When the app starts
/// again, its parts of the data disk go to crosvm as a prefetch request (crosvm
/// reads them into its own cache, at low disk priority) and its parts of the
/// read-only images are read into Windows' cache here. After a boot the app
/// started last is read ahead the same way.
pub(crate) struct AppReadahead {
    vm_dir: PathBuf,
    image_dir: PathBuf,
    /// crosvm's start: the trace's time zero (set once crosvm runs).
    started: Mutex<Instant>,
    /// Apps read ahead or being recorded in this start (each once).
    handled: Mutex<HashSet<String>>,
    /// Read handles of sparse images, shared with the boot read-ahead.
    held: Arc<HeldFiles>,
}

impl AppReadahead {
    pub(crate) fn new(vm_dir: &Path, image_dir: &Path, started: Instant) -> Arc<Self> {
        Arc::new(Self {
            vm_dir: vm_dir.to_path_buf(),
            image_dir: image_dir.to_path_buf(),
            started: Mutex::new(started),
            handled: Mutex::default(),
            held: Arc::default(),
        })
    }

    /// The read handles of sparse images (for the boot read-ahead, and to
    /// close them when the VM has ended).
    pub(crate) fn held(&self) -> Arc<HeldFiles> {
        self.held.clone()
    }

    /// crosvm has started now (the time zero of its read records).
    pub(crate) fn set_started(&self, started: Instant) {
        *self.started.lock().unwrap_or_else(|e| e.into_inner()) = started;
    }

    fn list_path(&self, package: &str) -> Option<PathBuf> {
        let safe = !package.is_empty() && package.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
        safe.then(|| self.vm_dir.join(APPS_DIR).join(format!("{package}.txt")))
    }

    /// `package` has just started (a process for an activity on screen).
    pub(crate) fn launched(self: &Arc<Self>, package: &str) {
        let Some(list) = self.list_path(package) else { return };
        let _ = fs::create_dir_all(self.vm_dir.join(APPS_DIR));
        let _ = fs::write(self.vm_dir.join(APPS_DIR).join(LAST_APP), package);
        if !self.handled.lock().unwrap_or_else(|e| e.into_inner()).insert(package.to_owned()) {
            return;
        }
        let fresh = fs::metadata(&list)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < APP_REFRESH_AFTER);
        // An old list is still better than none: read it ahead, and record a
        // new one meanwhile (crosvm records the guest's reads either way).
        if list.is_file() {
            self.prefetch(&list, false);
        }
        if !fresh {
            let this = self.clone();
            let elapsed = self.started.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
            let from_ms = (elapsed.as_millis() as u64).saturating_sub(1000);
            let _ = thread::Builder::new().name("neko-app-record".into()).spawn(move || {
                thread::sleep(APP_WINDOW + Duration::from_secs(3)); // crosvm flushes once a second
                let to_ms = from_ms + APP_WINDOW.as_millis() as u64;
                if let Ok(list_data) = slice_trace(&this.vm_dir.join(TRACE_DIR), from_ms, to_ms, "app".into()) {
                    let _ = fs::write(&list, list_data.to_text());
                }
            });
        }
    }

    /// Reads ahead in the background for the app started last (after a boot),
    /// unless it has already been started in this run. Not marked as handled:
    /// if the app starts meanwhile, its start reads ahead at full speed (crosvm
    /// ends the background request then and skips what it already has).
    pub(crate) fn prefetch_last(self: &Arc<Self>) {
        let Ok(package) = fs::read_to_string(self.vm_dir.join(APPS_DIR).join(LAST_APP)) else { return };
        let package = package.trim();
        let Some(list) = self.list_path(package).filter(|l| l.is_file()) else { return };
        if self.handled.lock().unwrap_or_else(|e| e.into_inner()).contains(package) {
            return;
        }
        self.prefetch(&list, true);
    }

    /// Data disk parts: a request to crosvm (`background`: only while Android
    /// does not read from the disk itself, crosvm patch 0019). Read-only
    /// images: read here, in the background only after a pause.
    fn prefetch(&self, list: &Path, background: bool) {
        let Some(list) = fs::read_to_string(list).ok().and_then(|t| parse(&t)) else { return };
        let control = self.vm_dir.join(CONTROL_DIR);
        let mut host_reads = Vec::new();
        for (name, ranges) in list.files {
            if self.vm_dir.join(&name).is_file() {
                let text: String = ranges.iter().map(|(o, l)| format!("{o} {l}\n")).collect();
                let request = if background { format!("{name}.prefetch-idle") } else { format!("{name}.prefetch") };
                let tmp = control.join(format!("{request}.tmp"));
                if fs::write(&tmp, text).is_ok() {
                    let _ = fs::rename(&tmp, control.join(request));
                }
            } else if self.image_dir.join(&name).is_file() {
                host_reads.push((self.image_dir.join(&name), ranges));
            }
        }
        if !host_reads.is_empty() {
            let held = self.held.clone();
            let _ = thread::Builder::new().name("neko-app-readahead".into()).spawn(move || {
                for (path, ranges) in &host_reads {
                    read_ranges(&held, path, ranges);
                }
            });
        }
    }
}

/// `package` from a line of Android's `am_proc_start` event if that process
/// was started to show an activity (an app the user opened).
pub(crate) fn launched_package(event_line: &str) -> Option<&str> {
    // [user, pid, uid, package, type, component]
    let fields = event_line.split_once('[')?.1;
    let mut parts = fields.split(',');
    let (_user, _pid, uid, package, kind) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let app_uid = uid.trim().parse::<u32>().ok().is_some_and(|u| u % 100_000 >= 10_000);
    (app_uid && kind.contains("top-activity")).then_some(package.trim())
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(not(windows))]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sparse_images_keep_their_handle() {
        let dir = std::env::temp_dir().join(format!("neko-held-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("system.img");
        fs::write(&plain, vec![7u8; 8192]).unwrap();
        let held = HeldFiles::default();
        assert_eq!(read_ranges(&held, &plain, &[(0, 4096), (4096, 100)]), 4196);
        assert!(held.0.lock().unwrap().is_empty(), "a normal file is not held");
        held.release();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn close_pieces_become_one_read() {
        let pieces = vec![(8192, 4096), (0, 4096), (4096, 4096), (10 * 1024 * 1024, 512)];
        assert_eq!(merge(pieces), vec![(0, 12288), (10 * 1024 * 1024, 512)]);
        // within the gap: joined, gap included
        assert_eq!(merge(vec![(0, 4096), (4096 + MERGE_GAP, 4096)]), vec![(0, 2 * 4096 + MERGE_GAP)]);
        // a piece inside another does not shrink it
        assert_eq!(merge(vec![(0, 100_000), (10, 10)]), vec![(0, 100_000)]);
    }

    #[test]
    fn trace_is_cut_at_the_end_of_the_boot() {
        let text = "5 4096 4096\n120 0 4096\n90000 1048576 4096\n12 99";
        let (first, ranges) = parse_trace(text, 60_000);
        assert_eq!(first, 5);
        assert_eq!(ranges, vec![(0, 8192)]);
    }

    #[test]
    fn app_starts_are_recognised() {
        let line = "[0,2032,10237,com.YoStarEN.AzurLane,next-top-activity,{com.YoStarEN.AzurLane/com.manjuu.azurlane.PrePermissionActivity}]";
        assert_eq!(launched_package(line), Some("com.YoStarEN.AzurLane"));
        // started for a broadcast, or a system process: not an app the user opened
        assert_eq!(launched_package("[0,3187,10237,com.YoStarEN.AzurLane,broadcast,{x}]"), None);
        assert_eq!(launched_package("[0,700,1000,com.android.settings,top-activity,{x}]"), None);
        assert_eq!(launched_package("garbage"), None);
    }

    #[test]
    fn trace_windows_pick_the_app_start() {
        let text = "500 0 4096\n61000 8192 4096\n62000 D 0 4096\n90000 12288 4096\n200000 65536 4096\n";
        let (first, ranges) = parse_trace_window(text, 60_000, 180_000);
        assert_eq!(first, 61_000);
        assert_eq!(ranges, vec![(8192, 8192)]);
    }

    #[test]
    fn list_round_trip() {
        let list = List {
            stamp: "2704277504-1761068820".into(),
            files: vec![("system.img".into(), vec![(0, 4096), (1 << 30, 65536)]), ("userdata.img".into(), vec![(512, 1)])],
        };
        let back = parse(&list.to_text()).unwrap();
        assert_eq!(back.stamp, list.stamp);
        assert_eq!(back.files, list.files);
        assert!(parse("something else").is_none());
    }

    #[test]
    fn recording_makes_the_list_and_reads_it_back() {
        let root = std::env::temp_dir().join(format!("neko-readahead-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (vm, image) = (root.join("vm"), root.join("image"));
        fs::create_dir_all(&vm).unwrap();
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join("system.img"), vec![7u8; 64 * 1024]).unwrap();
        fs::write(vm.join("userdata.img"), vec![1u8; 32 * 1024]).unwrap();

        assert!(boot_list_due(&vm, &image), "no list yet: record");
        let trace = prepare_trace(&vm).unwrap();
        fs::write(trace.join("system.img.reads"), "3 0 4096\n4 8192 4096\n").unwrap();
        fs::write(trace.join("userdata.img.reads"), "1 0 512\n2 D 0 4096\n70000 4096 4096\n").unwrap();
        finish_recording(&vm, &image, Duration::from_secs(60)).unwrap();
        assert!(!boot_list_due(&vm, &image), "fresh list: no new recording");

        let list = parse(&fs::read_to_string(vm.join(LIST)).unwrap()).unwrap();
        assert_eq!(list.files[0].0, "userdata.img", "first touched first");
        assert_eq!(list.files[1], ("system.img".to_owned(), vec![(0, 12288)]));

        let report = start(Mode::Wait, Arc::default(), &vm, &image, &[]);
        let report = report.lock().unwrap().clone();
        assert!(report.done);
        assert_eq!(report.bytes, 512 + 12288);
        let _ = fs::remove_dir_all(&root);
    }
}
