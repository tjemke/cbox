//! Per-session credentials and settings.
//!
//! Every file in `cred/` becomes one fw_cfg entry for the box (see
//! [`write_runtime_args`]), so this directory's contents are exactly what the
//! guest gets. What each entry holds, and how it is spelled, is
//! cbox-protocol's: the guest reads the same names and bytes.
//!
//! QEMU reads them all at startup, after which [`discard`] takes them away
//! again — the running box keeps its copies under /run/cbox.

use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::process::Command;
use std::{env, fs};

use anyhow::{bail, Context, Result};
use cbox_protocol::{cred, env_file, FW_CFG_PREFIX};

use crate::{Devshell, GitMode};

/// Write the session's keys and settings. The client key logs in; the host key
/// is pinned in `known_hosts`, so neither end trusts anything but this session.
pub fn write(
    run: &Path,
    git: GitMode,
    lan: bool,
    devshell: Devshell,
    shared: bool,
    pass_env: &[String],
) -> Result<()> {
    let dir = run.join("cred");
    keygen(&run.join("client"), "cbox")?;
    keygen(&dir.join(cred::HOSTKEY), "cbox-host")?;

    // ssh-keygen always writes the public half too; it must not stay in cred/
    // or it would become a pointless extra fw_cfg entry.
    let hostkey_pub = fs::read_to_string(dir.join(format!("{}.pub", cred::HOSTKEY)))?;
    fs::write(
        run.join("known_hosts"),
        format!("cbox {}\n", hostkey_pub.trim_end()),
    )?;
    fs::remove_file(dir.join(format!("{}.pub", cred::HOSTKEY)))?;

    fs::copy(run.join("client.pub"), dir.join(cred::AUTHORIZED_KEYS))?;
    fs::write(dir.join("git"), format!("{git}\n"))?;
    fs::write(dir.join("lan"), if lan { "1\n" } else { "0\n" })?;
    fs::write(dir.join("devshell"), format!("{devshell}\n"))?;
    fs::write(dir.join("shared"), if shared { "1\n" } else { "0\n" })?;

    let set: Vec<(&str, Vec<u8>)> = pass_env
        .iter()
        .filter_map(|name| {
            let value = env::var_os(name).filter(|v| !v.is_empty())?;
            Some((name.as_str(), value.into_vec()))
        })
        .collect();
    fs::write(dir.join(cred::ENV), env_file(&set))?;
    Ok(())
}

/// Write `runtime-args`, the hypervisor arguments that change per session:
/// the vsock CID, and one fw_cfg entry per file in `cred/`. guest.nix's
/// `extraArgsScript` prints the file, and microvm.nix's runner splices that
/// into QEMU's command line unquoted, which is why entry names are checked.
/// Call it once `cred/` is complete.
pub fn write_runtime_args(run: &Path) -> Result<()> {
    let cid = crate::session::cid(run)?;
    let mut names = Vec::new();
    for entry in fs::read_dir(run.join("cred"))? {
        let name = entry?.file_name();
        match name.to_str() {
            Some(n) if cred::is_valid_name(n) => names.push(n.to_string()),
            _ => bail!("cred/{} can't be passed to the box", name.to_string_lossy()),
        }
    }
    names.sort();
    fs::write(run.join("runtime-args"), runtime_args(&cid, &names))?;
    Ok(())
}

fn runtime_args(cid: &str, names: &[String]) -> String {
    let mut args = format!("-device vhost-vsock-pci,guest-cid={cid}");
    for n in names {
        args.push_str(&format!(" -fw_cfg name={FW_CFG_PREFIX}{n},file=cred/{n}"));
    }
    args.push('\n');
    args
}

/// Drop the fw_cfg files once QEMU has read them, so a long-lived session isn't
/// sitting on a second copy of its own host key.
pub fn discard(run: &Path) {
    let _ = fs::remove_dir_all(run.join("cred"));
}

fn keygen(path: &Path, comment: &str) -> Result<()> {
    let status = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(path)
        .status()
        .context("running ssh-keygen")?;
    if !status.success() {
        bail!("ssh-keygen failed for {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_args_name_every_entry() {
        assert_eq!(
            runtime_args("1234", &["env".into(), "git".into()]),
            "-device vhost-vsock-pci,guest-cid=1234 \
             -fw_cfg name=opt/cbox/env,file=cred/env \
             -fw_cfg name=opt/cbox/git,file=cred/git\n"
        );
    }
}
