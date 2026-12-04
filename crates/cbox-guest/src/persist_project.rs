//! `cbox-guest persist-project`: the project's directory for state kept
//! across boxes (cbox.persist.project), and, with `--sessions`, Claude Code's
//! per-project state linked into it from ~/.claude.
//!
//! Runs as the agent, never as root: everything under /work is the agent's
//! to plant symlinks in, and root following one would write wherever it
//! pointed. Bash history needs nothing here; guest.nix points HISTFILE into
//! the directory.

use std::fs::{self, OpenOptions};
use std::os::unix::fs::symlink;
use std::path::Path;

use anyhow::{Context, Result};
use cbox_protocol::GUEST_HOME;

/// What `--sessions` keeps, as paths under ~/.claude, mirrored under
/// `claude/` in the directory.
const SESSIONS: [&str; 4] = [
    "projects/-work", // transcripts, and the project's auto-memory
    "file-history",   // checkpoints behind /rewind
    "todos",
    "plans",
];

/// The up-arrow history. One file shared by every project on a normal
/// install; every box sees only /work, so it is per project here.
const HISTORY: &str = "history.jsonl";

pub fn run(dir: &Path, sessions: bool) -> Result<()> {
    set_up(dir, &Path::new(GUEST_HOME).join(".claude"), sessions)
        .with_context(|| format!("setting up {}", dir.display()))
}

fn set_up(dir: &Path, claude: &Path, sessions: bool) -> Result<()> {
    fs::create_dir_all(dir)?;
    // Transcripts and history can hold anything the agent saw.
    crate::ignore_all(dir)?;
    if !sessions {
        return Ok(());
    }
    let kept = dir.join("claude");
    for p in SESSIONS {
        fs::create_dir_all(kept.join(p))?;
        link(&kept.join(p), &claude.join(p))?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(kept.join(HISTORY))?;
    link(&kept.join(HISTORY), &claude.join(HISTORY))
}

/// `link` pointing at `target`, in place of a file or link already there.
/// The box's home is new, so normally nothing is.
fn link(target: &Path, link: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::symlink_metadata(link).is_ok_and(|m| !m.is_dir()) {
        fs::remove_file(link)?;
    }
    symlink(target, link).with_context(|| format!("linking {}", link.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_are_linked_into_the_directory() {
        let root = std::env::temp_dir().join(format!("cbox-guest-project-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("work/.cbox");
        let claude = root.join("home/.claude");

        set_up(&dir, &claude, false).unwrap();
        assert_eq!(fs::read(dir.join(".gitignore")).unwrap(), b"*\n");
        assert!(!dir.join("claude").exists());

        // A .gitignore of the project's own making stays.
        fs::write(dir.join(".gitignore"), "mine\n").unwrap();
        fs::create_dir_all(&claude).unwrap();
        fs::write(claude.join("todos"), "a stale file").unwrap();
        set_up(&dir, &claude, true).unwrap();
        assert_eq!(fs::read(dir.join(".gitignore")).unwrap(), b"mine\n");
        for p in SESSIONS.iter().chain(&[HISTORY]) {
            assert_eq!(
                fs::read_link(claude.join(p)).unwrap(),
                dir.join("claude").join(p),
                "{p}"
            );
        }
        assert!(dir.join("claude/history.jsonl").is_file());
        assert!(dir.join("claude/projects/-work").is_dir());

        // Run again: nothing changes.
        set_up(&dir, &claude, true).unwrap();
        assert_eq!(
            fs::read_link(claude.join("todos")).unwrap(),
            dir.join("claude/todos")
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
