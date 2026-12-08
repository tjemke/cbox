//! The `persist-global` feature's side of a session: where the store is,
//! whether the box is still there to read, and how to read it. The rest is in the
//! cbox-persist-global crate, which a build without the feature doesn't link.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use cbox_persist_global::Given;
use cbox_protocol::SSH_DEST;

use crate::proc::{interrupted, running};
use crate::session::{self, Session};
use crate::ssh;

pub fn hand_over(run: &Path) -> Result<Given> {
    cbox_persist_global::hand_over(&store()?, &run.join("cred"))
}

/// Once the session has ended, while the box is still up to be asked.
pub fn take_back(sess: &mut Session, given: Given) {
    let up = sess.qemu.as_ref().is_some_and(running);
    if !up || interrupted() {
        return;
    }
    let Ok(store) = store() else { return };
    cbox_persist_global::take_back(&store, given, |path| {
        let cat = ssh::ssh_box(&sess.run, [SSH_DEST, "--", "cat", path]).ok()?;
        cbox_persist_global::read_capped(cat, Duration::from_secs(10))
    });
}

fn store() -> Result<PathBuf> {
    Ok(cbox_persist_global::store_path(&session::home()?))
}
