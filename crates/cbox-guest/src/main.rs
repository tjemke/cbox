//! cbox's side in the box. guest.nix runs each subcommand where it used to
//! run a shell script: it declares when and as whom, this does the work.
//! What it shares with cbox on the host (names, paths, formats) is
//! cbox-protocol's.

mod cargo_target;
mod persist_global;
mod persist_project;
mod setup;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "cbox-guest", about = "cbox's side in the box")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Apply the session's settings at boot, as root, then mark the box ready
    Setup {
        /// cbox.persist.project's directory, when anything is kept there
        #[arg(long, value_name = "DIR")]
        persist_project: Option<PathBuf>,
        /// cbox.persist.project.sessions
        #[arg(long, requires = "persist_project")]
        sessions: bool,
    },

    /// Merge settings kept from earlier boxes into the agent's (the
    /// hand-over on stdin)
    PersistGlobal,

    /// Set up the project's directory for state kept across boxes
    PersistProject {
        /// The directory, in the shared one
        #[arg(long)]
        dir: PathBuf,
        /// Keep Claude Code's sessions there too
        #[arg(long)]
        sessions: bool,
    },

    /// Print the cargo target dir for the rustc on PATH, set up for this
    /// session; nothing when there is no rustc
    CargoTarget {
        /// Where the directories for each rustc go
        root: PathBuf,
        /// Delete the ones no session has started with for this many days
        #[arg(long, value_name = "DAYS")]
        retention_days: Option<u64>,
    },

    /// Delete what cargo-target set aside (run by it, in the background)
    #[command(hide = true)]
    RemoveTrash { root: PathBuf },
}

fn main() -> ExitCode {
    let result = match Cli::parse().cmd {
        Cmd::Setup {
            persist_project,
            sessions,
        } => setup::run(&setup::Options {
            persist_project,
            sessions,
        }),
        Cmd::PersistGlobal => persist_global::run(),
        Cmd::PersistProject { dir, sessions } => persist_project::run(&dir, sessions),
        Cmd::CargoTarget {
            root,
            retention_days,
        } => cargo_target::run(&root, retention_days),
        Cmd::RemoveTrash { root } => {
            cargo_target::remove_trash(&root);
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cbox-guest: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Give `dir` a .gitignore that ignores everything in it, unless it has one:
/// what cbox keeps in /work stays out of commits without touching the
/// project's own .gitignore.
fn ignore_all(dir: &Path) -> io::Result<()> {
    let path = dir.join(".gitignore");
    if !path.exists() {
        fs::write(path, "*\n")?;
    }
    Ok(())
}
