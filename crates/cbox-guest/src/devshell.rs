//! `cbox --devshell`: the project's devshell, as `nix print-dev-env` writes
//! it, worked out by the first session into the box for every session after
//! it. Every box starts with an empty store, so each box builds it again.
//! Runs as the agent: it evaluates and builds what /work says, which the
//! agent can write anyway, and nothing of it runs on the host.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

/// The directory `setup` makes for it, the agent's. Its being there is what
/// asks for a devshell at all.
pub const DIR: &str = "/run/cbox/devshell";

/// What `setup` says the session asked for: `auto` or `always`.
pub const MODE: &str = "/run/cbox/devshell-mode";

/// The project's devshell in `d`, worked out once per box: `env.sh` when the
/// project has one, nothing when it has none. On failure it leaves neither,
/// so the next session tries again.
pub fn prepare(d: &Path, project: &Path, nix: &Path, system: &str) -> Result<Option<PathBuf>> {
    // One session works it out; one that starts meanwhile waits for it. The
    // lock goes with the file, at the end of this function.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(d.join("lock"))
        .context("opening the devshell's lock")?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            eprintln!("cbox: waiting for another session to set up the devshell");
            lock.lock()
                .with_context(|| format!("could not lock {}", d.join("lock").display()))?;
        }
        Err(TryLockError::Error(e)) => {
            return Err(e).with_context(|| format!("could not lock {}", d.join("lock").display()));
        }
    }

    let env_sh = d.join("env.sh");
    if env_sh.exists() {
        return Ok(Some(env_sh));
    }
    if d.join("none").exists() {
        return Ok(None);
    }

    let Some(args) = which(project, nix, system)? else {
        File::create(d.join("none"))?;
        return Ok(None);
    };

    eprintln!("cbox: entering the devshell of {}", project.display());
    // --profile is a GC root: a nix-collect-garbage in the box can't take the
    // devshell away from the sessions using it.
    let new = d.join("env.sh.new");
    let status = Command::new(nix)
        .arg("print-dev-env")
        .arg("--profile")
        .arg(d.join("profile"))
        .args(&args)
        .stdin(Stdio::null())
        .stdout(File::create(&new)?)
        .status()
        .context("running nix print-dev-env")?;
    if !status.success() {
        bail!("nix print-dev-env failed ({status})");
    }
    fs::rename(&new, &env_sh)?;
    Ok(Some(env_sh))
}

/// What `nix develop` would take, as print-dev-env's arguments, without its
/// fallback to the default package: entering that can mean building the
/// whole project first. None when the project has no devshell.
fn which(project: &Path, nix: &Path, system: &str) -> Result<Option<Vec<OsString>>> {
    if project.join("flake.nix").exists() {
        // Spelled out, because builtins.getFlake reads a bare path as path:,
        // which copies untracked files too, where the CLI takes a git checkout
        // as git+file. stdin is /dev/null so Nix asks nothing, such as whether
        // to take a flake's nixConfig; the agent isn't a trusted user, so the
        // daemon would ignore it anyway.
        let scheme = if project.join(".git").exists() {
            "git+file://"
        } else {
            "path:"
        };
        let mut flake = OsString::from(scheme);
        flake.push(project);
        let expr = format!(
            r#"let s = (builtins.getFlake (builtins.getEnv "CBOX_FLAKE")).devShells or {{}};
               in if s ? "{system}" && s."{system}" ? default then "1" else "0""#
        );
        let out = Command::new(nix)
            .args(["eval", "--impure", "--raw", "--expr", &expr])
            .env("CBOX_FLAKE", &flake)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .context("running nix eval")?;
        if !out.status.success() {
            bail!("could not evaluate {}", flake.to_string_lossy());
        }
        if out.stdout.trim_ascii_end() == b"1" {
            let mut installable = flake;
            installable.push(format!("#devShells.{system}.default"));
            return Ok(Some(vec!["--no-write-lock-file".into(), installable]));
        }
    }
    let shell_nix = project.join("shell.nix");
    if shell_nix.exists() {
        return Ok(Some(vec!["--file".into(), shell_nix.into_os_string()]));
    }
    Ok(None)
}

/// The environment and working directory `env.sh` leaves: what a session
/// started in the devshell gets.
pub struct Entered {
    pub vars: Vec<(OsString, OsString)>,
    pub cwd: PathBuf,
}

/// Source `env_sh`, the project's own script, shellHook and all, in `bash`,
/// and report what it leaves. bash then execs `exe print-env`, so what comes
/// back is what an exec passes on, exported variables and the directory:
/// what the session's shell got when cbox-enter was a bash script that
/// sourced env.sh and then exec'd it. umask and ulimits a shellHook sets
/// don't come back. Its output goes to stderr, apart from the report.
pub fn source(bash: &Path, env_sh: &Path, exe: &Path) -> Result<Entered> {
    let out = Command::new(bash)
        .args(["--noprofile", "--norc", "-c"])
        .arg(r#". "$1" >&2; exec "$2" print-env"#)
        .arg("cbox-enter")
        .arg(env_sh)
        .arg(exe)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("running bash")?;
    if !out.status.success() {
        bail!(
            "sourcing {} ended the shell ({})",
            env_sh.display(),
            out.status
        );
    }
    parse_report(&out.stdout).context("reading what the devshell left")
}

/// `cbox-guest print-env`: the working directory, then each variable as
/// `NAME=value`, every record ending in NUL.
pub fn print_env() -> Result<()> {
    use std::io::Write;
    let mut out = std::env::current_dir()?.into_os_string().into_vec();
    out.push(0);
    for (name, value) in std::env::vars_os() {
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value.as_bytes());
        out.push(0);
    }
    std::io::stdout().write_all(&out)?;
    Ok(())
}

fn parse_report(raw: &[u8]) -> Result<Entered> {
    let mut records = raw.split(|&b| b == 0);
    let cwd = match records.next() {
        Some(cwd) if !cwd.is_empty() => PathBuf::from(OsString::from_vec(cwd.to_vec())),
        _ => bail!("no working directory"),
    };
    let vars = records
        .filter_map(|r| {
            let eq = r.iter().position(|&b| b == b'=')?;
            Some((
                OsString::from_vec(r[..eq].to_vec()),
                OsString::from_vec(r[eq + 1..].to_vec()),
            ))
        })
        .collect();
    Ok(Entered { vars, cwd })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_round_trips() {
        let e = parse_report(b"/work/sub\0PATH=/a:/b\0WEIRD=x=y\nz\0\0").unwrap();
        assert_eq!(e.cwd, Path::new("/work/sub"));
        assert_eq!(
            e.vars,
            [
                ("PATH".into(), "/a:/b".into()),
                ("WEIRD".into(), "x=y\nz".into())
            ]
        );
        assert!(parse_report(b"").is_err());
    }

    /// Through a real bash and this crate's own print-env, as the test
    /// binary can't be: what an env.sh exports and where it cds come back,
    /// what it doesn't export doesn't, and its output stays out of the report.
    #[test]
    fn sourcing_keeps_what_an_exec_would() {
        let dir = std::env::temp_dir().join(format!("cbox-guest-devshell-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        let env_sh = dir.join("env.sh");
        fs::write(
            &env_sh,
            format!(
                "export CBOX_T_EXPORTED='a b'\nCBOX_T_LOCAL=1\necho hook output\ncd {}\n",
                dir.join("sub").display()
            ),
        )
        .unwrap();
        // A stand-in for `cbox-guest print-env`: the same report, from sh.
        let printer = dir.join("print");
        fs::write(
            &printer,
            "#!/bin/sh\n[ \"$1\" = print-env ] || exit 9\npwd | tr '\\n' '\\0'\nenv -0\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&printer, fs::Permissions::from_mode(0o755)).unwrap();

        let bash = Path::new("bash");
        let e = source(bash, &env_sh, &printer).unwrap();
        let get = |n: &str| e.vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        assert_eq!(get("CBOX_T_EXPORTED"), Some("a b".into()));
        assert_eq!(get("CBOX_T_LOCAL"), None);
        assert_eq!(e.cwd, dir.join("sub"));

        fs::write(&env_sh, "exit 3\n").unwrap();
        assert!(source(bash, &env_sh, &printer).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
