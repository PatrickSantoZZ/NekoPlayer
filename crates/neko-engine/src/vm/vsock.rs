//! vsock on Linux: NekoPlayer reaches Android's adbd, and Android reaches
//! NekoPlayer's agent, through crosvm's vhost-vsock device, as they do through
//! named pipes on Windows. The pipe names of the other modules become
//! `vsock:<cid>:<port>` (connect to Android) and `vsock-listen:<port>` (wait
//! for Android) here.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;

/// Android's address on the vsock bus (crosvm `--vsock cid=`): one per
/// instance, as every VM on the computer needs its own.
pub fn guest_cid() -> u32 {
    super::guest_cid()
}

/// Where the player of the Android at `cid` takes connections to its port
/// `port` that another player passed on (see `agent::sys::serve`): in the
/// user's own runtime folder.
pub fn local_socket(port: u32, cid: u32) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("nekoplayer-vsock-{port}-{cid}.sock"))
}

/// What a pipe name means on Linux.
#[derive(Debug, PartialEq, Eq)]
pub enum Name {
    Connect { cid: u32, port: u32 },
    Listen { port: u32 },
}

pub fn parse(name: &str) -> Option<Name> {
    if let Some(rest) = name.strip_prefix("vsock-listen:") {
        return rest.parse().ok().map(|port| Name::Listen { port });
    }
    let (cid, port) = name.strip_prefix("vsock:")?.split_once(':')?;
    Some(Name::Connect { cid: cid.parse().ok()?, port: port.parse().ok()? })
}

fn address(cid: u32, port: u32) -> libc::sockaddr_vm {
    // SAFETY: a plain C struct; all zero is valid before the fields are set.
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_cid = cid;
    addr.svm_port = port;
    addr
}

fn socket() -> io::Result<OwnedFd> {
    // SAFETY: a plain call; the descriptor is owned right away.
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Connects to `port` of `cid`; the connection reads and writes like a file.
pub fn connect(cid: u32, port: u32) -> io::Result<File> {
    let fd = socket()?;
    let addr = address(cid, port);
    // SAFETY: the address struct is valid for its size.
    let r = unsafe {
        libc::connect(
            fd.as_raw_fd(),
            (&addr as *const libc::sockaddr_vm).cast(),
            std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(fd))
}

/// Waits for connections from Android on `port`.
pub struct Listener(OwnedFd);

impl Listener {
    pub fn bind(port: u32) -> io::Result<Self> {
        let fd = socket()?;
        let addr = address(libc::VMADDR_CID_ANY, port);
        // SAFETY: as in `connect`.
        let r = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_vm).cast(),
                std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        };
        // SAFETY: a plain call on our socket.
        if r != 0 || unsafe { libc::listen(fd.as_raw_fd(), 8) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(fd))
    }

    /// The next connection and the address (CID) of the VM it comes from, or
    /// `None` after half a second without one (so the caller can look at its
    /// stop flag).
    pub fn accept(&self) -> io::Result<Option<(File, u32)>> {
        let mut poll = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut poll, 1, 500) } <= 0 {
            return Ok(None);
        }
        let mut peer = address(0, 0);
        let mut length = std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t;
        // SAFETY: the address buffer is valid for `length` bytes; the descriptor is owned right away.
        let fd = unsafe {
            libc::accept4(self.0.as_raw_fd(), (&mut peer as *mut libc::sockaddr_vm).cast(), &mut length, libc::SOCK_CLOEXEC)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor nobody else owns.
        Ok(Some((File::from(unsafe { OwnedFd::from_raw_fd(fd) }), peer.svm_cid)))
    }
}

/// Ends reads and writes waiting on `file` in other threads.
pub fn shut_down(file: &File) {
    // SAFETY: a plain call on a descriptor we own.
    unsafe { libc::shutdown(file.as_raw_fd(), libc::SHUT_RDWR) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_names() {
        assert_eq!(parse("vsock:3:5555"), Some(Name::Connect { cid: 3, port: 5555 }));
        assert_eq!(parse("vsock-listen:5000"), Some(Name::Listen { port: 5000 }));
        assert_eq!(parse(r"\\.\pipe\x"), None);
    }
}
