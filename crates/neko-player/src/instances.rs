//! Several Androids side by side: each instance has its own folder
//! (`data\instances\<id>\`, settings and disks) and runs in its own NekoPlayer
//! process and window (`NekoPlayer.exe --instance <id>`). The Android image is
//! shared (read only).

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use neko_paths::Layout;

use crate::settings::{DEFAULT_INSTANCE, INSTANCE_FILE, InstanceConfig};
use crate::store;

/// One instance, as the manager lists it.
pub struct Entry {
    pub id: String,
    pub config: InstanceConfig,
    pub running: bool,
    /// What its disks take on the disk.
    pub bytes: u64,
}

/// Instance ids: lower-case letters, digits and dashes (they become folder,
/// pipe and log names).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The disk files of an instance that hold Android's data (copied by a clone).
const DISKS: [&str; 3] = ["userdata.img", "metadata.img", "cache.img"];
/// Read-ahead lists, worth keeping in a clone (same apps).
const KEEP_ON_CLONE: [&str; 1] = ["readahead.txt"];

pub fn list(layout: &Layout) -> Vec<Entry> {
    let mut entries: Vec<Entry> = fs::read_dir(layout.instances())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join(INSTANCE_FILE).is_file() || e.file_name() == DEFAULT_INSTANCE)
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().into_owned();
            valid_id(&id).then(|| {
                let dir = e.path();
                let config: InstanceConfig = store::load(&dir.join(INSTANCE_FILE));
                let bytes = DISKS.iter().map(|d| neko_engine::vm::disks::allocated_bytes(&dir.join("vm").join(d))).sum();
                Entry { running: crate::single::running(layout.root(), &id), id, config, bytes }
            })
        })
        .collect();
    entries.sort_by_key(|e| (e.id != DEFAULT_INSTANCE, e.config.number, e.id.clone()));
    entries
}

/// Whether an instance other than `own` is open (in another NekoPlayer window).
pub fn others_running(layout: &Layout, own: &str) -> bool {
    fs::read_dir(layout.instances())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .any(|id| id != own && valid_id(&id) && crate::single::running(layout.root(), &id))
}

/// The next free instance number (0 is the first instance).
fn next_number(layout: &Layout) -> u32 {
    list(layout).iter().map(|e| e.config.number).max().map_or(0, |n| n + 1)
}

/// A free id for a new instance ("instance-2", ...).
fn new_id(layout: &Layout) -> String {
    (2..).map(|n| format!("instance-{n}")).find(|id| !layout.instance(id).exists()).expect("a free id")
}

/// Makes a new, empty instance (Android sets itself up on its first start).
pub fn create(layout: &Layout, name: &str, ram_mb: u32, cores: u32) -> io::Result<String> {
    let id = new_id(layout);
    let mut config = InstanceConfig { name: name.trim().to_owned(), number: next_number(layout), ..Default::default() };
    config.android.ram_mb = ram_mb;
    config.android.cores = cores;
    config.migrate();
    store::save(&config, &layout.instance(&id).join(INSTANCE_FILE))?;
    Ok(id)
}

/// Progress of a clone, shared with the window that shows it.
#[derive(Default)]
pub struct CloneProgress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    pub error: std::sync::Mutex<Option<String>>,
}

/// Copies instance `from` (which must not run) into a new one named `name`,
/// on a background thread: its settings and its data with every app (the disks
/// sparse, only what Android wrote). The copy gets its own serial number.
pub fn clone(layout: &Layout, from: &str, name: &str) -> Arc<CloneProgress> {
    let progress = Arc::new(CloneProgress::default());
    let (layout, from, name, p) = (layout.clone(), from.to_owned(), name.trim().to_owned(), progress.clone());
    std::thread::spawn(move || {
        let result = clone_now(&layout, &from, &name, &p);
        if let Err(e) = result {
            *p.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
        }
        p.finished.store(true, Ordering::Relaxed);
    });
    progress
}

fn clone_now(layout: &Layout, from: &str, name: &str, p: &CloneProgress) -> io::Result<()> {
    let source = layout.instance(from);
    let id = new_id(layout);
    let target = layout.instance(&id);
    let vm_from = source.join("vm");
    let vm_to = target.join("vm");
    fs::create_dir_all(&vm_to)?;
    let total = DISKS.iter().map(|d| neko_engine::vm::disks::allocated_bytes(&vm_from.join(d))).sum();
    p.total.store(total, Ordering::Relaxed);
    let result = (|| {
        for disk in DISKS {
            if vm_from.join(disk).is_file() {
                neko_engine::vm::disks::copy_sparse(&vm_from.join(disk), &vm_to.join(disk), &p.done, &p.cancel)?;
            }
        }
        for file in KEEP_ON_CLONE {
            let _ = fs::copy(vm_from.join(file), vm_to.join(file));
        }
        let mut config: InstanceConfig = store::load(&source.join(INSTANCE_FILE));
        config.name = name.to_owned();
        config.number = next_number(layout);
        config.window = None;
        // Written last: an instance only counts once its settings exist.
        store::save(&config, &target.join(INSTANCE_FILE))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&target);
    }
    result
}

/// Deletes an instance that does not run: its settings and disks.
pub fn delete(layout: &Layout, id: &str) -> io::Result<()> {
    if !valid_id(id) || crate::single::running(layout.root(), id) {
        return Err(io::Error::other("instance is running"));
    }
    fs::remove_dir_all(layout.instance(id))
}

/// Opens instance `id` in its own NekoPlayer window (brings it to the front
/// if it already runs).
pub fn open(id: &str) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe).args(["--instance", id]).spawn().map(drop)
}

/// `--instance <id>` from the command line, if valid.
pub fn from_args(args: impl Iterator<Item = String>) -> Option<String> {
    let mut args = args.skip_while(|a| a != "--instance").skip(1);
    args.next().filter(|id| valid_id(id))
}

/// Whether the instance folder exists (or is the default one, made on demand).
pub fn exists(layout: &Layout, id: &str) -> bool {
    id == DEFAULT_INSTANCE || Path::new(&layout.instance(id)).join(INSTANCE_FILE).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_arguments() {
        assert!(valid_id("main") && valid_id("instance-2"));
        assert!(!valid_id("") && !valid_id("Main") && !valid_id("../x") && !valid_id("a b"));
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter();
        assert_eq!(from_args(args(&["NekoPlayer.exe", "--instance", "instance-2"])), Some("instance-2".into()));
        assert_eq!(from_args(args(&["NekoPlayer.exe", "--instance", "..\\evil"])), None);
        assert_eq!(from_args(args(&["NekoPlayer.exe"])), None);
    }

    #[test]
    fn create_clone_delete() {
        let root = std::env::temp_dir().join(format!("neko-instances-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let layout = Layout::at(&root);
        store::save(&InstanceConfig::default(), &layout.instance(DEFAULT_INSTANCE).join(INSTANCE_FILE)).unwrap();
        fs::create_dir_all(layout.instance(DEFAULT_INSTANCE).join("vm")).unwrap();
        fs::write(layout.instance(DEFAULT_INSTANCE).join("vm").join("userdata.img"), vec![7u8; 10_000]).unwrap();
        fs::write(layout.instance(DEFAULT_INSTANCE).join("vm").join("serial"), "NekoVM").unwrap();

        let id = create(&layout, "Idle", 2048, 2).unwrap();
        assert_eq!(id, "instance-2");
        let p = clone(&layout, DEFAULT_INSTANCE, "Copy");
        while !p.finished.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(p.error.lock().unwrap().is_none());
        let entries = list(&layout);
        let names: Vec<_> = entries.iter().map(|e| e.config.name.as_str()).collect();
        assert_eq!(names, ["", "Idle", "Copy"]);
        let numbers: Vec<_> = entries.iter().map(|e| e.config.number).collect();
        assert_eq!(numbers, [0, 1, 2]);
        let copy = layout.instance("instance-3").join("vm");
        assert_eq!(fs::read(copy.join("userdata.img")).unwrap(), vec![7u8; 10_000]);
        assert!(!copy.join("serial").exists(), "the copy gets its own serial");
        delete(&layout, "instance-2").unwrap();
        assert_eq!(list(&layout).len(), 2);
        let _ = fs::remove_dir_all(&root);
    }
}
