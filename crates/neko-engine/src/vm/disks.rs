//! Disk images of a crosvm instance, kept in `data\instances\<id>\vm\`.
//!
//! The system and vendor images are used read-only straight from the Android
//! image folder. Each instance owns:
//! - `userdata.img`: Android's `/data`, a raw ext4 file system. Google's emulator
//!   also hands Android an empty ext4 one; Android encrypts it on the first boot.
//! - `metadata.img`: the encryption keys, a copy of the image's empty one.
//! - `cache.img`: Android's `/cache`.
//!
//! The files are sparse and reserve nothing: `/data` is 512 GB for new
//! instances but takes only what Android stores (plus about 1.5 GB for the file
//! system's own tables once Android has encrypted it). Space Android frees goes
//! back to Windows through trims (see `vm::trim_regularly`).
//!
//! The size cannot grow later: Android encrypts the whole `/data` file system,
//! so it cannot be resized from Windows, and Android has no root to do it.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Disks {
    pub userdata: PathBuf,
    pub metadata: PathBuf,
    pub cache: PathBuf,
}

const CACHE_BYTES: u64 = 66 * 1024 * 1024;
const BLOCK: u64 = 4096;

impl Disks {
    pub fn in_dir(dir: &Path) -> Self {
        Self { userdata: dir.join("userdata.img"), metadata: dir.join("metadata.img"), cache: dir.join("cache.img") }
    }

    /// Creates missing disks. `image_dir` is the Android image, `mke2fs` the ext4
    /// tool from Google's platform tools. Returns true for a new `/data`, i.e.
    /// Android's very first start in this instance.
    pub fn prepare(&self, image_dir: &Path, mke2fs: &Path, data_gb: u32) -> io::Result<bool> {
        let fresh = !self.userdata.exists();
        if fresh {
            let partial = self.userdata.with_extension("img.partial");
            let bytes = u64::from(data_gb.max(8)) * 1024 * 1024 * 1024;
            sparse_file(&partial, bytes)?;
            format_ext4(mke2fs, &partial, bytes / BLOCK)?;
            fs::rename(&partial, &self.userdata)?;
        }
        if !self.metadata.exists() {
            fs::copy(image_dir.join("encryptionkey.img"), &self.metadata)?;
        }
        if !self.cache.exists() {
            sparse_file(&self.cache, CACHE_BYTES)?;
        }
        Ok(fresh)
    }
}

/// An empty file of `bytes` that only takes space where it is written.
fn sparse_file(path: &Path, bytes: u64) -> io::Result<()> {
    let file = File::create(path)?;
    set_sparse(&file)?;
    file.set_len(bytes)
}

#[cfg(windows)]
fn set_sparse(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    let mut returned = 0u32;
    // SAFETY: valid file handle, no buffers.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(not(windows))]
fn set_sparse(_file: &File) -> io::Result<()> {
    Ok(()) // `set_len` already leaves holes on Linux file systems
}

/// Writes an empty ext4 file system with the features Android's `/data` needs
/// (quotas, encryption, fs-verity). Raw, not Android's sparse format: crosvm
/// can only read those.
fn format_ext4(mke2fs: &Path, image: &Path, blocks: u64) -> io::Result<()> {
    let mut command = Command::new(mke2fs);
    command
        .args(["-F", "-q", "-t", "ext4", "-b", "4096", "-L", "data", "-O", "quota,project,encrypt,verity"])
        // The same tables as a 64 GB file system, whatever the size: Android
        // encrypts (writes) every table block on its first start, so the
        // default for 512 GB (32 M files, 1 GB journal) would take ~9 GB for
        // nothing. 4 M files is 80 times what a phone full of games uses.
        .args(["-N", "4194304", "-J", "size=512"])
        .arg(image)
        .arg(blocks.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = command.output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("mke2fs failed: {}", String::from_utf8_lossy(&out.stderr).trim())))
    }
}
