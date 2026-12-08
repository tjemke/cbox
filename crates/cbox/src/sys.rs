//! The system calls std doesn't expose, through `nix`'s safe wrappers: the
//! workspace forbids `unsafe` code. Every call here is one the bash original
//! made too.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::path::Path;

use anyhow::{Context, Result};
use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::sys::signal::kill;
use nix::sys::stat::{umask, Mode};
use nix::unistd::{access, getgid, getuid, AccessFlags, Pid, User};

/// Session directories hold the private keys and the API token; nothing in
/// them is ever meant to be group- or world-readable.
pub fn set_private_umask() {
    umask(Mode::from_bits_truncate(0o077));
}

/// N random bytes. cbox needs very little randomness and needs it rarely, so
/// reading the device beats taking on a crate for it.
pub fn urandom<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("reading /dev/urandom")?;
    Ok(buf)
}

/// `kill -0`: does this pid name a process we could signal?
pub fn alive(pid: i32) -> bool {
    pid > 0 && kill(Pid::from_raw(pid), None).is_ok()
}

/// `access(2)`. std has no equivalent, and the obvious substitute — opening the
/// device to see whether it opens — is not a thing to do to /dev/kvm in passing.
pub fn accessible(path: &str, mode: AccessFlags) -> bool {
    access(Path::new(path), mode).is_ok()
}

/// Who the guest's virtiofsd should translate host-owned files to.
pub fn uid_gid() -> (u32, u32) {
    (getuid().as_raw(), getgid().as_raw())
}

/// The name of the user cbox runs as, from the passwd entry for the real
/// uid: the user /dev/kvm's permissions are checked against, which $USER
/// need not be (after `su`, or set by hand). For error messages, so a uid
/// without an entry is just its number.
pub fn whoami() -> String {
    let uid = getuid();
    match User::from_uid(uid) {
        Ok(Some(user)) => user.name,
        _ => format!("uid {uid}"),
    }
}

/// `--flag=VALUE` where VALUE is a path, which on Unix need not be UTF-8.
/// Going through `OsString` keeps such a path exact instead of lossily
/// stringifying it on the way to a child process.
pub fn opt(prefix: &str, value: impl AsRef<OsStr>) -> OsString {
    let mut o = OsString::from(prefix);
    o.push(value);
    o
}

/// `poll(2)` on one fd for input, for at most `timeout_ms`. A signal landing
/// mid-poll counts as "not yet", so the caller's loop gets to check for it.
pub fn readable(fd: impl AsFd, timeout_ms: u16) -> Result<bool> {
    let mut fds = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::from(timeout_ms)) {
        Ok(n) => Ok(n > 0),
        Err(Errno::EINTR) => Ok(false),
        Err(e) => Err(e).context("poll"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoami_names_the_real_user_whatever_user_says() {
        let name = whoami();
        assert!(!name.is_empty());
        // The same answer the system's own `id -un` gives.
        let id = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        if id.status.success() {
            assert_eq!(name, String::from_utf8_lossy(&id.stdout).trim());
        }
    }
}
