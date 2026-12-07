//! `cbox-guest setup`: applies the session's settings, then touches
//! [`READY`]. Runs as root, from the cbox-setup unit, before anyone can log
//! in. cbox waits for the ready file before starting the agent, so a failure
//! here fails closed: the session never starts. Only the conveniences at the
//! end, restoring kept state, fail open.
//!
//! What it leaves in /run/cbox is read by sshd (the host key and
//! authorized_keys) and by `cbox-guest enter` (env, id, devshell,
//! devshell-mode, shared).

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{chown, DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use cbox_protocol::{cred, Devshell, GitMode, Settings, FW_CFG_PREFIX, READY};

/// Where the kernel's qemu_fw_cfg driver shows the entries by name.
const FW_CFG_BY_NAME: &str = "/sys/firmware/qemu_fw_cfg/by_name";

const RUN: &str = "/run/cbox";

/// The box's id, for `cbox-guest enter` to put in the session's
/// environment.
pub const ID: &str = "/run/cbox/id";

/// Who the session belongs to (guest.nix's `users.users.agent`).
const AGENT: &str = "agent";

/// What `setup` is told beyond what the session's entries say: what the
/// image was built with.
pub struct Options {
    /// cbox.persist.project's directory, when anything is kept there.
    pub persist_project: Option<PathBuf>,
    /// cbox.persist.project.sessions.
    pub sessions: bool,
}

pub fn run(opts: &Options) -> Result<()> {
    // Loaded at boot already (boot.kernelModules); this only makes sure.
    let _ = Command::new("modprobe")
        .arg("qemu_fw_cfg")
        .stdout(Stdio::null())
        .status();
    let entries = Entries {
        dir: Path::new(FW_CFG_BY_NAME).join(FW_CFG_PREFIX),
    };
    let settings = entries.settings()?;
    let agent = User::named(AGENT)?;
    let run = Path::new(RUN);

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(run)?;
    fs::set_permissions(run, fs::Permissions::from_mode(0o755))?;

    write(
        &run.join("ssh_host_ed25519_key"),
        &entries.need(cred::HOSTKEY)?,
        0o600,
    )?;
    write(
        &run.join("authorized_keys"),
        &entries.need(cred::AUTHORIZED_KEYS)?,
        0o644,
    )?;
    if let Some(env) = entries.get(cred::ENV)? {
        let path = run.join("env");
        write(&path, &env, 0o400)?;
        chown(&path, Some(agent.uid), Some(agent.gid))?;
    }

    // Only for the prompt, so an id that couldn't be one is left out rather
    // than failing the session.
    if cbox_protocol::is_box_id(&settings.id) {
        write(
            Path::new(ID),
            format!("{}\n", settings.id).as_bytes(),
            0o644,
        )?;
    }

    if settings.lan {
        // The image's egress filter, which keeps private and LAN
        // destinations out of reach.
        command(Command::new("nft").args(["delete", "table", "inet", "cbox-egress"]))?;
    }

    // cbox --devshell. The directory being there is what asks cbox-enter for
    // the devshell, and it's the agent's, as whom cbox-enter builds it there.
    // The mode beside it is root's, like the rest of /run/cbox.
    if matches!(settings.devshell, Devshell::Auto | Devshell::Always) {
        let dir = run.join("devshell");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .or_else(exists_ok)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        chown(&dir, Some(agent.uid), Some(agent.gid))?;
        write(
            &run.join("devshell-mode"),
            format!("{}\n", settings.devshell).as_bytes(),
            0o644,
        )?;
    }

    // Another box had /work, or a directory in or around it, open when this
    // one started. Locks don't reach across boxes, so what keeps state in
    // /work behind one can look here and go elsewhere.
    if settings.shared {
        write(&run.join("shared"), b"", 0o600)?;
    }

    // Host git executes hooks and config from .git (core.fsmonitor on every
    // `git status`). Read-only mode makes .git a read-only mount point: not
    // writable, not renamable, not replaceable. A link is followed, as the
    // host's git would.
    let git = Path::new("/work/.git");
    if settings.git == GitMode::Ro && (git.is_dir() || git.is_file()) {
        command(Command::new("mount").arg("--bind").arg(git).arg(git))?;
        command(
            Command::new("mount")
                .args(["-o", "remount,bind,ro"])
                .arg(git),
        )?;
    }

    // Conveniences, not protections: a box that can't restore its state
    // still starts. Both run as the agent, whose files they are.
    if let Some(kept) = entries.get(cred::PERSIST_GLOBAL)? {
        fail_open(
            "restore settings from earlier boxes",
            as_agent(&["persist-global"], Some(&kept)),
        );
    }
    if let Some(dir) = &opts.persist_project {
        let mut args = vec![
            "persist-project".as_ref(),
            "--dir".as_ref(),
            dir.as_os_str(),
        ];
        if opts.sessions {
            args.push("--sessions".as_ref());
        }
        fail_open(&format!("set up {}", dir.display()), as_agent(&args, None));
    }

    write(Path::new(READY), b"", 0o600)
}

/// The session's entries, as fw_cfg shows them.
struct Entries {
    dir: PathBuf,
}

impl Entries {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let path = self.dir.join(name).join("raw");
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn need(&self, name: &str) -> Result<Vec<u8>> {
        self.get(name)?
            .with_context(|| format!("the session has no {name} entry"))
    }

    /// Missing: the defaults.
    fn settings(&self) -> Result<Settings> {
        match self.get(cred::SETTINGS)? {
            Some(raw) => Settings::decode(&raw).context("reading the session's settings"),
            None => Ok(Settings::default()),
        }
    }
}

/// Replace `path` with `bytes`, at `mode` whatever was there.
fn write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(bytes)?;
    f.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn exists_ok(e: io::Error) -> io::Result<()> {
    if e.kind() == io::ErrorKind::AlreadyExists {
        Ok(())
    } else {
        Err(e)
    }
}

fn command(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("running {:?}", cmd.get_program()))?;
    if !status.success() {
        bail!("{cmd:?} failed ({status})");
    }
    Ok(())
}

/// This binary's `args`, as the agent, with `stdin` piped in.
fn as_agent<S: AsRef<std::ffi::OsStr>>(args: &[S], stdin: Option<&[u8]>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new("runuser");
    cmd.args(["-u", AGENT, "--"]).arg(exe).args(args);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = cmd.spawn().context("running runuser")?;
    if let Some(bytes) = stdin {
        // Dropped at the end of the statement, which closes the pipe.
        child.stdin.take().expect("piped").write_all(bytes)?;
    }
    let status = child.wait()?;
    if !status.success() {
        bail!("exited with {status}");
    }
    Ok(())
}

fn fail_open(what: &str, result: Result<()>) {
    if let Err(e) = result {
        eprintln!("cbox-setup: could not {what}: {e:#}");
    }
}

struct User {
    uid: u32,
    gid: u32,
}

impl User {
    /// The user's id and primary group, from the passwd database.
    fn named(name: &str) -> Result<User> {
        let c = CString::new(name).expect("no NUL");
        // getpwnam's result is valid until the next call; both ids are
        // copied out before anything else can make one.
        let pw = unsafe { libc::getpwnam(c.as_ptr()) };
        if pw.is_null() {
            bail!("no user {name}");
        }
        let (uid, gid) = unsafe { ((*pw).pw_uid, (*pw).pw_gid) };
        Ok(User { uid, gid })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_read_by_name() {
        let dir = std::env::temp_dir().join(format!("cbox-guest-setup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let entries = Entries { dir: dir.clone() };

        // No settings entry: the strictest defaults.
        assert_eq!(entries.settings().unwrap(), Settings::default());
        assert!(entries.need(cred::HOSTKEY).is_err());

        fs::create_dir_all(dir.join(cred::SETTINGS)).unwrap();
        fs::write(
            dir.join(cred::SETTINGS).join("raw"),
            br#"{"git":"rw","lan":true,"devshell":"auto","shared":false}"#,
        )
        .unwrap();
        let s = entries.settings().unwrap();
        assert_eq!(
            (s.git, s.lan, s.devshell),
            (GitMode::Rw, true, Devshell::Auto)
        );

        fs::write(dir.join(cred::SETTINGS).join("raw"), b"{").unwrap();
        assert!(entries.settings().is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn written_files_take_their_mode_whatever_was_there() {
        let dir = std::env::temp_dir().join(format!("cbox-guest-write-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f");
        fs::write(&f, b"old and longer").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o666)).unwrap();
        write(&f, b"new", 0o400).unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o400
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
