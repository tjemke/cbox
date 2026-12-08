//! The target dir cargo builds in for this session (cbox.rust.targetDir),
//! which `cbox-guest enter` exports as CARGO_TARGET_DIR, and the cleanup of
//! ones no session uses any more.
//!
//! One directory per rustc, the session's, which is the devshell's when it
//! has one. cargo names what each rustc builds apart from what any other
//! builds anyway (`rustc -vV` goes into every hash), so nothing is shared
//! between them, and a directory per rustc is what cleanup goes by.
//!
//! Boxes of different images share these directories, so the name has to
//! stay what it was: the first 16 hex digits of the SHA-256 of `rustc -vV`'s
//! output, with its trailing newlines replaced by one.

use std::env;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// Touched by cbox-setup when another box had /work open as this one
/// started. Locks don't reach across boxes, so this box builds on its own
/// disk instead.
const SHARED: &str = "/run/cbox/shared";

/// Each session touches this in the directory it starts with; cleanup goes
/// by its age, and leaves directories without one alone.
const USED: &str = ".cbox-used";

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The directory for the rustc on PATH, set up for this session; none when
/// there is no rustc to build with.
pub fn target_dir(root: &Path, retention_days: Option<u64>) -> Result<Option<PathBuf>> {
    // No rustc, or a rustup proxy with no toolchain: nothing to build with.
    let Some(info) = rustc_info() else {
        return Ok(None);
    };
    let key = key(&info);
    let dir = if Path::new(SHARED).exists() {
        let home = env::var_os("HOME").context("HOME is not set")?;
        let dir = Path::new(&home).join(".cache/cbox/cargo-target").join(&key);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        dir
    } else {
        let dir = root.join(&key);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        crate::ignore_all(root)?;
        fs::write(dir.join(".cbox-rustc"), &info)?;
        touch(&dir.join(USED))?;
        // Only here, where no other box was on the directory when this one
        // started: an older box still running would be using one of the
        // others.
        if let Some(days) = retention_days {
            if set_aside(root, &dir, days) {
                remove_in_background(root);
            }
        }
        dir
    };
    Ok(Some(dir))
}

/// `rustc -vV` as the shell's `$(...)` had it, with the newline printf put
/// back: trailing newlines down to one.
fn rustc_info() -> Option<Vec<u8>> {
    let out = Command::new("rustc")
        .arg("-vV")
        .stderr(Stdio::inherit())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut info = out.stdout;
    while info.last() == Some(&b'\n') {
        info.pop();
    }
    info.push(b'\n');
    Some(info)
}

fn key(info: &[u8]) -> String {
    Sha256::digest(info)
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn touch(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .set_modified(SystemTime::now())
}

/// Set aside each rustc's directory in `root` that no session has started
/// with for over `days` days (as `find -mtime +days` counts them), other
/// than `keep`. Whether there is anything set aside to delete, from now or
/// from a session that didn't get to finish. Renaming is instant, deleting
/// gigabytes over virtiofs isn't, so that happens in the background. Best
/// effort throughout.
fn set_aside(root: &Path, keep: &Path, days: u64) -> bool {
    for name in stale(root, keep, days, SystemTime::now()) {
        let from = root.join(&name);
        let to = root.join(format!(".trash-{name}-{}", std::process::id()));
        let _ = fs::rename(from, to);
    }
    trash(root).next().is_some()
}

/// `cbox-guest remove-trash ROOT`, left running when this exits.
fn remove_in_background(root: &Path) {
    let Ok(exe) = env::current_exe() else { return };
    let mut rm = Command::new(exe);
    rm.arg("remove-trash")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A process group of its own: the hangup a terminal sends when the
    // session ends, or the connection drops, goes to the foreground group,
    // and this isn't in it. (Tested against setsid, which this replaced:
    // both survive either way, while one left in the session's group gets
    // the SIGHUP.)
    rm.process_group(0);
    let _ = rm.spawn();
}

/// The names in `root` to set aside: directories (or links to them) not
/// starting with a dot, with a `.cbox-used` older than `days` whole days.
fn stale(root: &Path, keep: &Path, days: u64, now: SystemTime) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let dir = root.join(&name);
        if name.starts_with('.') || dir == keep || !dir.is_dir() {
            continue;
        }
        let Ok(used) = fs::metadata(dir.join(USED)) else {
            continue;
        };
        let Ok(age) = used.modified().map(|t| now.duration_since(t)) else {
            continue;
        };
        if used.is_file() && age.is_ok_and(|a| a.as_secs() / DAY.as_secs() > days) {
            names.push(name);
        }
    }
    names
}

fn trash(root: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".trash-"))
        .map(|e| e.path())
}

/// `cbox-guest remove-trash`: what [`set_aside`] set aside. Links are removed,
/// not followed.
pub fn remove_trash(root: &Path) {
    for path in trash(root) {
        let _ = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => fs::remove_dir_all(&path),
            _ => fs::remove_file(&path),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn the_key_is_what_the_shell_made_it() {
        // printf '%s\n' "$(printf 'rustc 1.99.0\nhost: x\n\n')" | sha256sum | cut -c1-16
        let info = b"rustc 1.99.0\nhost: x\n";
        let out = Command::new("sh")
            .arg("-c")
            .arg("printf '%s\\n' \"$(printf 'rustc 1.99.0\\nhost: x\\n\\n')\" | sha256sum | cut -c1-16")
            .output()
            .unwrap();
        assert_eq!(key(info), String::from_utf8(out.stdout).unwrap().trim());
        assert_eq!(key(info).len(), 16);
    }

    #[test]
    fn only_unused_directories_of_ours_are_stale() {
        let root = env::temp_dir().join(format!("cbox-guest-target-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now = SystemTime::now();
        let mk = |name: &str, age_days: Option<u64>| {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            if let Some(days) = age_days {
                let f = fs::File::create(d.join(USED)).unwrap();
                f.set_modified(now - DAY * days as u32 - Duration::from_secs(60))
                    .unwrap();
            }
        };
        mk("old", Some(40));
        mk("just-over", Some(31));
        mk("thirty", Some(30)); // 30 whole days: find -mtime +30 says no
        mk("recent", Some(1));
        mk("foreign", None);
        mk("current", Some(90));
        mk(".hidden", Some(90));
        fs::write(root.join("file"), "").unwrap();

        let mut got = stale(&root, &root.join("current"), 30, now);
        got.sort();
        assert_eq!(got, ["just-over", "old"]);

        assert!(set_aside(&root, &root.join("current"), 30));
        assert!(!root.join("old").exists());
        remove_trash(&root);
        assert_eq!(trash(&root).count(), 0);
        assert!(!set_aside(&root, &root.join("current"), 30));
        for kept in ["thirty", "recent", "foreign", "current", ".hidden", "file"] {
            assert!(root.join(kept).exists(), "{kept}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
