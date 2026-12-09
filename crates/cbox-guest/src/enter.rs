//! `cbox-guest enter`, which every way into a box (`cbox`, `cbox attach`)
//! runs over ssh as cbox-enter: it sets up the session's environment, cds to
//! /work, and execs the command in a login shell, or a login shell alone.
//!
//! In order, each step seeing what the ones before it set:
//!
//! 1. The variables cbox passed in (`--env`, the token), and CBOX_ID, the
//!    box's id as `cbox ls` lists it, which the prompt starts with.
//! 2. With `--lsp`, the LSP plugins' marketplaces start downloading in the
//!    background (see [`lsp`](crate::lsp)), while the rest is set up.
//! 3. With `--devshell=auto` or `always`, the project's devshell. `auto`
//!    fails open: a project with no devshell, or one that doesn't build,
//!    gets a plain shell (to fix it from, in the second case). `always`
//!    fails closed: no devshell, no session.
//! 4. cbox.rust's target dir, for the rustc the devshell brought, if any.
//! 5. With `--lsp`, the plugins for the servers now on PATH, once the
//!    download is done or has had its time.
//! 6. With cbox.memoryGuard, Claude Code's tool memory cap, and a scope of
//!    the session's own under the agent's systemd user manager rather than
//!    the ssh login's session scope, which root owns. Two things follow from
//!    where it lands:
//!    - Its parent, app.slice, belongs to the agent, so Claude Code can
//!      create its tool memory cgroup (claude-code-bash) next to the scope
//!      and move Bash tool commands into it. Without a writable parent it
//!      silently runs them uncapped. CLAUDE_CODE_TOOL_MEMORY_LIMIT is what
//!      switches that on.
//!    - OOMPolicy=continue: systemd's default for a scope is `stop`, which
//!      ends every process in it, the harness included, as soon as the
//!      kernel OOM-kills any one of them.
//!
//!    Fails open: if the user manager can't take the scope, the session
//!    starts without one, with a warning.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result};
use cbox_protocol::{read_env_file, Devshell};
use serde::Deserialize;

use crate::{cargo_target, devshell, lsp, setup};

/// The variables cbox passed in; `setup` leaves them here, the agent's.
const ENV: &str = "/run/cbox/env";

const WORK: &str = "/work";

/// The box's id, for the prompt (nix/guest/default.nix's starship settings).
const ID_VAR: &str = "CBOX_ID";

/// What the image was built with: nix/guest/default.nix writes it to the store,
/// and cbox-enter's wrapper passes its path.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    /// The shell sessions run in.
    pub bash: PathBuf,
    /// For the devshell.
    pub nix: PathBuf,
    /// The devshell's system, as in devShells.<system>.default.
    pub system: String,
    /// cbox.memoryGuard, when it's on.
    pub memory_guard: Option<MemoryGuard>,
    /// cbox.rust.targetDir, when it's on.
    pub cargo_target: Option<CargoTarget>,
    /// cbox.lsp, for sessions started with `cbox --lsp`.
    pub lsp: Option<lsp::Config>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryGuard {
    pub systemd_run: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CargoTarget {
    pub root: PathBuf,
    pub retention_days: Option<u64>,
}

/// Returns only when the session can't start; otherwise it becomes the
/// session's shell.
pub fn run(config: &Path, cmd: &[OsString]) -> Result<ExitCode> {
    let raw = fs::read(config).with_context(|| format!("reading {}", config.display()))?;
    let config: Config = serde_json::from_slice(&raw).context("reading cbox-enter's config")?;

    if let Ok(raw) = fs::read(ENV) {
        for (name, value) in read_env_file(&raw) {
            env::set_var(OsString::from_vec(name), OsString::from_vec(value));
        }
    }
    if let Ok(id) = fs::read_to_string(setup::ID) {
        env::set_var(ID_VAR, id.trim());
    }
    env::set_current_dir(WORK).with_context(|| format!("entering {WORK}"))?;

    let plugins = config
        .lsp
        .as_ref()
        .filter(|_| Path::new(setup::LSP).exists())
        .and_then(lsp::start);

    if Path::new(devshell::DIR).is_dir() {
        if let Err(code) = enter_devshell(&config) {
            return Ok(code);
        }
    }

    if let Some(t) = &config.cargo_target {
        if env::var_os("CARGO_TARGET_DIR").is_none_or(|v| v.is_empty()) {
            match cargo_target::target_dir(&t.root, t.retention_days) {
                Ok(Some(dir)) => env::set_var("CARGO_TARGET_DIR", dir),
                Ok(None) => {}
                Err(e) => eprintln!(
                    "cbox-enter: no target dir of the box's own; cargo builds in the project's ({e:#})"
                ),
            }
        }
    }

    if let Some(p) = plugins {
        p.finish();
    }

    let mut wrap = Vec::new();
    if let Some(guard) = &config.memory_guard {
        cap_tool_memory();
        wrap = scope(&guard.systemd_run);
    }

    let mut session = match wrap.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg(&config.bash);
            c
        }
        None => Command::new(&config.bash),
    };
    if cmd.is_empty() {
        session.arg("-l");
    } else {
        session
            .args(["-lc", r#"exec "$@""#, "cbox-enter"])
            .args(cmd);
    }
    let e = session.exec();
    Err(e).with_context(|| format!("starting {}", config.bash.display()))
}

/// Step 2. `Err` is the exit code when the session must not start.
fn enter_devshell(config: &Config) -> Result<(), ExitCode> {
    let always =
        fs::read_to_string(devshell::MODE).is_ok_and(|m| m.trim() == Devshell::Always.to_string());
    let d = Path::new(devshell::DIR);
    let entered =
        devshell::prepare(d, Path::new(WORK), &config.nix, &config.system).and_then(|found| {
            match found {
                Some(env_sh) => {
                    let exe = env::current_exe()?;
                    devshell::source(&config.bash, &env_sh, &exe).map(Some)
                }
                None => Ok(None),
            }
        });
    match entered {
        Ok(Some(e)) => {
            adopt(e);
            Ok(())
        }
        Ok(None) if always => {
            eprintln!(
                "cbox-enter: /work has no devShells.{}.default or shell.nix,",
                config.system
            );
            eprintln!("            and --devshell=always needs one");
            Err(ExitCode::FAILURE)
        }
        Ok(None) => Ok(()),
        Err(e) if always => {
            eprintln!("cbox-enter: could not set up the devshell, and --devshell=always needs it;");
            eprintln!("            start with --devshell=auto for a shell to fix it from ({e:#})");
            Err(ExitCode::FAILURE)
        }
        Err(e) => {
            eprintln!("cbox-enter: could not set up the devshell; starting without it ({e:#})");
            Ok(())
        }
    }
}

/// Make what the devshell left this process's environment and directory.
/// What bash keeps for itself stays as it was here. The devshell sets SHELL
/// to stdenv's bash, which has no readline; the session's shell stays the
/// login one.
fn adopt(entered: devshell::Entered) {
    const OWN: [&str; 5] = ["SHELL", "SHLVL", "_", "PWD", "OLDPWD"];
    let own = |name: &OsStr| OWN.iter().any(|o| name == *o);
    let unset: Vec<OsString> = env::vars_os()
        .map(|(n, _)| n)
        .filter(|n| !own(n) && !entered.vars.iter().any(|(m, _)| m == n))
        .collect();
    for name in unset {
        env::remove_var(name);
    }
    for (name, value) in entered.vars {
        if !own(&name) {
            env::set_var(name, value);
        }
    }
    if env::set_current_dir(&entered.cwd).is_ok() {
        env::set_var("PWD", &entered.cwd);
    }
}

/// Claude Code's own default for its tool memory cap, total - max(2 GiB,
/// 15%), which it only applies when a flag on its servers says so; setting
/// the variable turns the cap on regardless. Worked out per session rather
/// than in the image because `cbox --mem` sizes each box when it starts. A
/// value passed in with `cbox --env CLAUDE_CODE_TOOL_MEMORY_LIMIT` wins;
/// "none" turns the cap off.
fn cap_tool_memory() {
    if env::var_os("CLAUDE_CODE_TOOL_MEMORY_LIMIT").is_some_and(|v| !v.is_empty()) {
        return;
    }
    // sysinfo(2)'s total RAM, which is what /proc/meminfo's MemTotal shows.
    let Ok(total) = nix::sys::sysinfo::sysinfo().map(|s| s.ram_total()) else {
        return;
    };
    if let Some(cap) = tool_memory_cap(total) {
        env::set_var("CLAUDE_CODE_TOOL_MEMORY_LIMIT", cap.to_string());
    }
}

fn tool_memory_cap(total: u64) -> Option<u64> {
    let reserve = (total * 15 / 100).max(2 << 30);
    // Below 1 GiB a cap kills more than it saves; leave it off.
    let cap = total.checked_sub(reserve)?;
    (cap >= 1 << 30).then_some(cap)
}

/// The command that runs the session in a scope of its own, if the user
/// manager will make one. --expand-environment=no: systemd-run otherwise
/// expands $VAR in the command's arguments the way a unit file would, so a
/// `$HOME` meant for the shell would arrive already expanded.
fn scope(systemd_run: &Path) -> Vec<OsString> {
    let scope: Vec<OsString> = [
        systemd_run.as_os_str(),
        "--user".as_ref(),
        "--scope".as_ref(),
        "--quiet".as_ref(),
        "--collect".as_ref(),
        "--expand-environment=no".as_ref(),
        "--description=cbox session".as_ref(),
        "-p".as_ref(),
        "OOMPolicy=continue".as_ref(),
        "-p".as_ref(),
        "MemoryAccounting=yes".as_ref(),
        "--".as_ref(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let works = Command::new(&scope[0])
        .args(&scope[1..])
        .arg("true")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if works {
        return scope;
    }
    eprintln!("cbox-enter: no scope from the systemd user manager; starting without");
    eprintln!("            one, so a command that runs out of memory can take the");
    eprintln!("            session down with it");
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_is_what_the_shell_worked_out() {
        const GIB: u64 = 1 << 30;
        // Old: reserve = max(total * 15 / 100, 2 GiB); cap if >= 1 GiB.
        assert_eq!(tool_memory_cap(8 * GIB), Some(8 * GIB - 2 * GIB));
        assert_eq!(
            tool_memory_cap(32 * GIB),
            Some(32 * GIB - 32 * GIB * 15 / 100)
        );
        assert_eq!(tool_memory_cap(3 * GIB), Some(GIB));
        assert_eq!(tool_memory_cap(3 * GIB - 1), None);
        assert_eq!(tool_memory_cap(GIB), None);
    }

    #[test]
    fn the_config_is_read_strictly() {
        let c: Config = serde_json::from_str(
            r#"{"bash": "/b", "nix": "/n", "system": "x86_64-linux",
                "memoryGuard": {"systemdRun": "/s"},
                "cargoTarget": {"root": "/work/.cbox/target", "retentionDays": null},
                "lsp": null}"#,
        )
        .unwrap();
        assert_eq!(c.cargo_target.unwrap().retention_days, None);
        assert!(serde_json::from_str::<Config>(
            r#"{"bash": "/b", "nix": "/n", "system": "s", "memoryGuard": null,
                "cargoTarget": null, "lsp": null, "extra": 1}"#
        )
        .is_err());
    }
}
