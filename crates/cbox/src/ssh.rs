//! Getting into a box, and handing it text to run.
//!
//! The command ssh carries crosses into a shell we don't control the parsing
//! of, so its quoting (shlex's) is load-bearing: it is what keeps a project
//! path or an argument containing a quote from being read as anything but a
//! literal.

use std::ffi::OsString;
use std::path::Path;

use anyhow::Result;
use cbox_protocol::{GUEST_ENTER, SSH_DEST};
use duct::Expression;

use crate::session;
use crate::sys::opt;

/// How long ssh lets a box go quiet before it gives up with 255: a keepalive
/// every `ALIVE_INTERVAL_S` seconds, `ALIVE_COUNT_MAX` of them unanswered.
/// This is only about a guest that's alive but not answering. A VM that has
/// exited takes its vsock connection with it, and ssh sees that immediately.
/// What makes a guest go quiet is nearly always memory: with no swap it can
/// stall for minutes before the kernel kills anything. OpenSSH's default of
/// three keepalives gave up after 45 s and took the whole box with it.
const ALIVE_INTERVAL_S: u64 = 15;
const ALIVE_COUNT_MAX: u64 = 8;
pub const ALIVE_TIMEOUT_S: u64 = ALIVE_INTERVAL_S * ALIVE_COUNT_MAX;

/// One shell-quoted string for the guest's login shell to parse. ssh joins its
/// trailing arguments with spaces and hands the result to a shell regardless,
/// so the quoting has to survive that round trip rather than fight it.
fn remote_cmd(cmd: &[String]) -> String {
    let words = std::iter::once(GUEST_ENTER).chain(cmd.iter().map(String::as_str));
    shlex::try_join(words).expect("arguments from the command line hold no NUL")
}

/// The one way into a box: ssh over vsock, pinned host key, session key only,
/// and nothing from the user's ssh config, known_hosts or agent; then `args`.
pub fn ssh_box<I, A>(dir: &Path, args: I) -> Result<Expression>
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    let cid = session::cid(dir)?;
    let mut all: Vec<OsString> = vec!["-F".into(), "/dev/null".into(), "-i".into()];
    all.push(dir.join("client").into());
    for o in [
        "IdentitiesOnly=yes".into(),
        "IdentityAgent=none".into(),
        opt("UserKnownHostsFile=", dir.join("known_hosts")),
        "GlobalKnownHostsFile=/dev/null".into(),
        "HostKeyAlias=cbox".into(),
        "StrictHostKeyChecking=yes".into(),
        format!("ProxyCommand=socat - VSOCK-CONNECT:{cid}:22").into(),
        "BatchMode=yes".into(),
        "ConnectTimeout=5".into(),
        "LogLevel=ERROR".into(),
        format!("ServerAliveInterval={ALIVE_INTERVAL_S}").into(),
        format!("ServerAliveCountMax={ALIVE_COUNT_MAX}").into(),
    ] {
        all.push("-o".into());
        all.push(o);
    }
    all.extend(args.into_iter().map(Into::into));
    Ok(duct::cmd("ssh", all))
}

/// Whether the guest's sshd answers right now: a fresh connection that runs
/// `true`. Bounded by ConnectTimeout for the connection, and by `limit`
/// overall, for a guest that accepts the connection and then stalls.
pub fn answers(dir: &Path, limit: std::time::Duration) -> bool {
    let Ok(ssh) = ssh_box(dir, [SSH_DEST, "--", "true"]) else {
        return false;
    };
    let Ok(child) = ssh
        .stdin_null()
        .stdout_null()
        .stderr_null()
        .unchecked()
        .start()
    else {
        return false;
    };
    crate::proc::wait_bounded(&child, limit).is_some_and(|s| s.success())
}

/// An interactive session running CMD, or a login shell when CMD is empty.
///
/// The bare `--` is consumed by ssh itself: once it has taken the destination
/// it restarts option parsing, so `--` ends the options rather than becoming
/// the first word of the remote command.
pub fn interactive(dir: &Path, cmd: &[String]) -> Result<Expression> {
    ssh_box(dir, ["-t", SSH_DEST, "--", &remote_cmd(cmd)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_cmd_is_one_parsable_word_list() {
        assert_eq!(remote_cmd(&[]), GUEST_ENTER);
        assert_eq!(
            remote_cmd(&["claude".into(), "--model".into(), "opus".into()]),
            format!("{GUEST_ENTER} claude --model opus")
        );
    }

    #[test]
    fn every_word_survives_a_shell_as_it_was() {
        let cases = [
            "claude", "a b", "it's", "$(id)", "x\ny", "`id`", "\\", "", "-n", "{a,b}", "!!",
            "\u{a0}",
        ];
        let words: Vec<String> = cases.iter().map(|c| c.to_string()).collect();
        // What the guest's login shell gets: the command, then each word on
        // a line of its own.
        let line = remote_cmd(&words);
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("set -- {line}; shift; printf '%s\\n' \"$@\""))
            .output()
            .unwrap();
        let got = String::from_utf8(out.stdout).unwrap();
        let want: String = cases.iter().map(|c| format!("{c}\n")).collect();
        assert_eq!(got, want);
    }
}
