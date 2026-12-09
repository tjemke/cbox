//! cbox's side in the box. nix/guest/default.nix runs each subcommand where it
//! used to run a shell script: it declares when and as whom, this does the
//! work. `enter` is what a session starts with; `setup` is what the box does
//! once at boot, before anyone logs in. What it shares with cbox on the host
//! (names, paths, formats) is cbox-protocol's.

mod cargo_target;
mod devshell;
mod enter;
mod lsp;
mod persist_global;
mod persist_project;
mod setup;

use std::ffi::OsString;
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
    /// Start a session: what cbox-enter runs, with the image's config
    Enter {
        /// What the image was built with (nix/guest/default.nix writes it)
        #[arg(long)]
        config: PathBuf,
        /// The command to run in a login shell (default: a login shell)
        #[arg(last = true, value_name = "CMD")]
        cmd: Vec<OsString>,
    },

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

    /// Delete the target dirs enter set aside (run by it, in the background)
    #[command(hide = true)]
    RemoveTrash { root: PathBuf },

    /// Report the environment and directory, for enter's devshell
    #[command(hide = true)]
    PrintEnv,
    /// Add the LSP plugins' marketplaces and report their servers (run by
    /// enter, in the background)
    #[command(hide = true)]
    LspPrepare {
        #[arg(long)]
        claude: PathBuf,
        #[arg(last = true)]
        marketplaces: Vec<String>,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().cmd {
        Cmd::Enter { config, cmd } => match enter::run(&config, &cmd) {
            Ok(code) => return code,
            Err(e) => Err(e),
        },
        Cmd::Setup {
            persist_project,
            sessions,
        } => setup::run(&setup::Options {
            persist_project,
            sessions,
        }),
        Cmd::PersistGlobal => persist_global::run(),
        Cmd::PersistProject { dir, sessions } => persist_project::run(&dir, sessions),
        Cmd::RemoveTrash { root } => {
            cargo_target::remove_trash(&root);
            Ok(())
        }
        Cmd::PrintEnv => devshell::print_env(),
        Cmd::LspPrepare {
            claude,
            marketplaces,
        } => lsp::prepare(&claude, &marketplaces),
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
