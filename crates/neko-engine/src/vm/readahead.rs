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

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// The list in the instance's `vm` folder.
const LIST: &str = "readahead.txt";
/// crosvm's read records while recording.
const TRACE_DIR: &str = "readahead-trace";
const LIST_HEADER: &str = "# NekoPlayer boot readahead 1";
/// A list older than this is recorded again.
const REFRESH_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);
/// How long crosvm records (it stops by itself after this).
const TRACE_SECS: u64 = 300;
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

/// The folder crosvm records into if this start should record, else `None`.
/// Prepares it (empty).
pub(crate) fn recording_dir(vm_dir: &Path, image_dir: &Path) -> Option<PathBuf> {
    let list = vm_dir.join(LIST);
    let fresh = fs::metadata(&list)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < REFRESH_AFTER);
    let same_image = parse(&fs::read_to_string(&list).unwrap_or_default())
        .is_some_and(|l| l.stamp == image_stamp(image_dir));
    let forced = std::env::var_os("NEKO_READAHEAD_RECORD").is_some();
    if fresh && same_image && !forced {
        return None;
    }
    let dir = vm_dir.join(TRACE_DIR);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Environment for crosvm while recording.
pub(crate) fn recording_env(dir: &Path) -> [(&'static str, std::ffi::OsString); 2] {
    [("CROSVM_DISK_TRACE", dir.into()), ("CROSVM_DISK_TRACE_SECS", TRACE_SECS.to_string().into())]
}

/// Turns the recording into the list: the reads of the first `until` of the
/// boot (from crosvm's start to "Android is set up"), per disk image in the
/// order the boot first touched it. Removes the records.
pub(crate) fn finish_recording(vm_dir: &Path, image_dir: &Path, until: Duration) -> io::Result<()> {
    let dir = vm_dir.join(TRACE_DIR);
    let until_ms = until.as_millis() as u64;
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".reads")) else {
            continue;
        };
        let (first, ranges) = parse_trace(&fs::read_to_string(&path)?, until_ms);
        if !ranges.is_empty() {
            files.push((first, name.to_owned(), ranges));
        }
    }
    files.sort_by_key(|(first, ..)| *first);
    let list = List {
        stamp: image_stamp(image_dir),
        files: files.into_iter().map(|(_, name, ranges)| (name, ranges)).collect(),
    };
    fs::write(vm_dir.join(LIST), list.to_text())?;
    fs::remove_dir_all(&dir)
}

/// (ms of the first read, merged pieces) of one crosvm record.
fn parse_trace(text: &str, until_ms: u64) -> (u64, Vec<(u64, u64)>) {
    let mut first = u64::MAX;
    let mut pieces = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace().map(str::parse::<u64>);
        let (Some(Ok(ms)), Some(Ok(offset)), Some(Ok(len))) = (parts.next(), parts.next(), parts.next()) else {
            continue; // the last line may be cut off
        };
        if ms <= until_ms && len > 0 {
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
/// parts follow, on a background thread unless `mode` is [`Mode::Wait`].
/// Image file names are looked up in `vm_dir`, then `image_dir`.
pub(crate) fn start(mode: Mode, vm_dir: &Path, image_dir: &Path, programs: &[PathBuf]) -> SharedReport {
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
            let bytes = programs_bytes + images.iter().map(|(path, ranges)| read_ranges(path, ranges)).sum::<u64>();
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
fn read_ranges(path: &Path, ranges: &[(u64, u64)]) -> u64 {
    let Ok(file) = File::open(path) else { return 0 };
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

        let trace = recording_dir(&vm, &image).expect("no list yet: record");
        fs::write(trace.join("system.img.reads"), "3 0 4096\n4 8192 4096\n").unwrap();
        fs::write(trace.join("userdata.img.reads"), "1 0 512\n70000 4096 4096\n").unwrap();
        finish_recording(&vm, &image, Duration::from_secs(60)).unwrap();
        assert!(!trace.exists(), "records are removed");
        assert!(recording_dir(&vm, &image).is_none(), "fresh list: no new recording");

        let list = parse(&fs::read_to_string(vm.join(LIST)).unwrap()).unwrap();
        assert_eq!(list.files[0].0, "userdata.img", "first touched first");
        assert_eq!(list.files[1], ("system.img".to_owned(), vec![(0, 12288)]));

        let report = start(Mode::Wait, &vm, &image, &[]);
        let report = report.lock().unwrap().clone();
        assert!(report.done);
        assert_eq!(report.bytes, 512 + 12288);
        let _ = fs::remove_dir_all(&root);
    }
}
