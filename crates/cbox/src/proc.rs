//! Child processes, and the signals that cut them short.
//!
//! cbox is mostly an orchestrator: three long-lived helpers per box plus a
//! stream of short ssh invocations. The whole job of this module is that none
//! of them outlive us. [`terminate`] is bounded so a wedged child can't hold a
//! session directory open forever, and [`watch_signals`] keeps a stray SIGTERM
//! from bypassing `Session`'s cleanup the way a default signal disposition
//! would.
//!
//! The children are duct handles. Waiting, waiting with a limit and killing
//! are duct's; what is left here is cbox's own policy: which signals unwind
//! rather than kill, that the child in the foreground gets a SIGTERM when one
//! arrives, and how a child's status becomes ours. duct waits with waitid,
//! which leaves the pid reserved until the wait is over, so the signal thread
//! can signal the foreground child while the main thread waits on it without
//! ever reaching a process that has since taken over the number.

use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitCode, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use duct::unix::HandleExt;
use duct::{Expression, Handle};
use nix::sys::signal::Signal;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static FOREGROUND: Mutex<Option<Arc<Handle>>> = Mutex::new(None);

/// INT/TERM/HUP have to unwind rather than kill us outright, or the VM, its
/// disks and the session's keys outlive the process. The handler thread
/// SIGTERMs whatever child is in the foreground so the main thread's wait
/// returns and `Session::drop` gets to run — the bash original's
/// `trap 'exit 130'` reaching its `trap cleanup EXIT`.
pub fn watch_signals() -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])
        .context("installing signal handlers")?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            INTERRUPTED.store(true, Ordering::SeqCst);
            let foreground = FOREGROUND.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(child) = foreground.as_ref() {
                let _ = child.send_signal(Signal::SIGTERM as i32);
            }
        }
    });
    Ok(())
}

/// Whether a signal has arrived. Long waits poll this so they give up promptly
/// instead of running out their own deadline first.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Run a child that owns the terminal, letting [`watch_signals`] cut it
/// short. Returns the child's status even when it was the signal that ended it.
pub fn wait_foreground(child: &Expression, name: &str) -> Result<ExitStatus> {
    let child = Arc::new(
        child
            .unchecked()
            .start()
            .with_context(|| format!("starting {name}"))?,
    );
    set_foreground(Some(child.clone()));
    let status = child.wait().map(|out| out.status);
    set_foreground(None);
    status.with_context(|| format!("waiting for {name}"))
}

fn set_foreground(child: Option<Arc<Handle>>) {
    *FOREGROUND.lock().unwrap_or_else(PoisonError::into_inner) = child;
}

/// Start with stdout and stderr in one log file and stdin closed. These logs
/// are the only record of what a box's filesystem and network looked like, and
/// the first thing to read when a boot goes wrong.
pub fn spawn_logged(child: Expression, log: &Path, name: &str) -> Result<Handle> {
    let out = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    child
        .stdin_null()
        .stdout_file(out)
        .stderr_to_stdout()
        .unchecked()
        .start()
        .with_context(|| format!("starting {name}"))
}

/// Whether the child is still running.
pub fn running(child: &Handle) -> bool {
    matches!(child.try_wait(), Ok(None))
}

/// Wait up to `limit`, then kill: the bash original's `timeout 20 ...`. The
/// child's status if it got to exit by itself.
pub fn wait_bounded(child: &Handle, limit: Duration) -> Option<ExitStatus> {
    match child.wait_timeout(limit) {
        Ok(Some(out)) => Some(out.status),
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
        Err(_) => None,
    }
}

/// SIGTERM, wait a little, then SIGKILL.
pub fn terminate(child: Handle, grace: Duration) {
    let _ = child.send_signal(Signal::SIGTERM as i32);
    wait_bounded(&child, grace);
}

/// A child's status as our own exit status, shells' 128+N convention included.
pub fn exit_code(status: ExitStatus) -> ExitCode {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    ExitCode::from(code as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sh(script: &str) -> Handle {
        duct::cmd("sh", ["-c", script]).unchecked().start().unwrap()
    }

    #[test]
    fn a_bounded_wait_has_the_status_or_kills() {
        assert_eq!(
            wait_bounded(&sh("exit 3"), Duration::from_secs(5)).and_then(|s| s.code()),
            Some(3)
        );
        let started = Instant::now();
        let slow = sh("exec sleep 30");
        assert_eq!(wait_bounded(&slow, Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!running(&slow), "killed and reaped");
    }

    #[test]
    fn terminate_lets_sigterm_do_its_work_first() {
        let d = std::env::temp_dir().join(format!("cbox-proc-term-{}", std::process::id()));
        let _ = std::fs::remove_file(&d);
        let child = sh(&format!(
            "trap 'touch {}; exit 0' TERM; sleep 30 & wait",
            d.display()
        ));
        std::thread::sleep(Duration::from_millis(200)); // the trap is set
        terminate(child, Duration::from_secs(5));
        assert!(d.exists(), "the child's TERM trap ran");
        std::fs::remove_file(&d).unwrap();
    }

    #[test]
    fn statuses_become_exit_codes_as_in_a_shell() {
        let code = |script: &str| exit_code(sh(script).wait().unwrap().status);
        assert_eq!(code("exit 0"), ExitCode::SUCCESS);
        assert_eq!(code("exit 7"), ExitCode::from(7));
        assert_eq!(code("kill -TERM $$"), ExitCode::from(128 + 15));
    }
}
