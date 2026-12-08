//! cbox: a fresh NixOS microVM per session, with one host directory at /work.
//!
//! A box is three processes we own — virtiofsd for the shared directory, passt
//! for the network, QEMU for the VM — plus ssh over vsock to get in. This file
//! is only the command-line surface; the work is in:
//!
//! - [`session`]: the per-box directory, its lifetime, and finding existing ones
//! - [`cred`]: the keys and settings the guest reads out of fw_cfg
//! - [`ssh`]: getting into a box and handing it text to run
//! - [`proc`]: child processes and the signals that cut them short
//! - [`boot`]: `cbox run`, which creates a box
//! - [`size`]: `--cpus` and `--mem`, which size it
//! - [`commands`]: the verbs that work on a box you already have
//! - `persist_global`: carrying chosen Claude Code settings to later boxes,
//!   with the `persist-global` feature only (the work is in
//!   crates/cbox-persist-global)

mod boot;
mod commands;
mod cred;
#[cfg(feature = "persist-global")]
mod persist_global;
mod proc;
mod session;
mod size;
mod ssh;
mod sys;

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::ExitCode;

use cbox_protocol::{Devshell, GitMode};
use clap::builder::{BoolishValueParser, TypedValueParser};
use clap::{Args, Parser, Subcommand};

impl RunArgs {
    /// --lsp or --no-lsp, whichever came last; without either, CBOX_LSP
    /// (`env`, its value); without that, off. CBOX_LSP isn't clap's `env`:
    /// clap counts a value from the environment as given, so --no-lsp would
    /// conflict with it instead of overriding it (clap-rs/clap#5591). uv
    /// reads its flag-backed variables the same way, for the same reason.
    fn lsp(&self, env: Option<&OsStr>) -> Result<bool, String> {
        match (self.lsp, self.no_lsp) {
            (true, _) => Ok(true),
            (_, true) => Ok(false),
            (false, false) => Ok(env_bool("CBOX_LSP", env)?.unwrap_or(false)),
        }
    }
}

/// A boolean from the environment, parsed by clap's own BoolishValueParser
/// (yes/no, true/false, on/off, 1/0, ...) so it takes what a flag would;
/// unset or empty is `None`.
fn env_bool(name: &str, value: Option<&OsStr>) -> Result<Option<bool>, String> {
    let Some(v) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    BoolishValueParser::new()
        .parse_ref(&clap::Command::new("cbox"), None, v)
        .map(Some)
        .map_err(|_| format!("{name}={v:?} is not a boolean (1 or 0, yes or no)"))
}

/// `run` is the default subcommand, so `cbox ~/src/thing` works: clap's own
/// pattern for it, run's arguments at the top level and a subcommand that may
/// be left out, but not both at once.
#[derive(Parser)]
#[command(
    name = "cbox",
    version,
    about = "A fresh NixOS microVM per session, with one host directory at /work",
    after_help = "`run` is the default: `cbox [options] [DIR] [-- CMD...]`.\n\
                  A project directory named like a subcommand needs `cbox run DIR`.",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    #[command(flatten)]
    run: RunArgs,
}

impl Cli {
    /// The subcommand, `run` when none was given.
    fn into_cmd(self) -> Cmd {
        self.cmd.unwrap_or(Cmd::Run(self.run))
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Boot a fresh box with DIR (default: $PWD) at /work
    ///
    /// CMD defaults to a login shell. Exiting it destroys the box.
    Run(RunArgs),

    /// Another shell in a running box
    Attach {
        /// Session id; optional when only one box is running (see `cbox ls`)
        id: Option<String>,
        /// Command to run in the box (default: a login shell)
        #[arg(last = true, value_name = "CMD")]
        cmd: Vec<String>,
    },

    /// Watch/drive the box's display (:99) in a VNC viewer
    View {
        /// Session id; optional when only one box is running (see `cbox ls`)
        id: Option<String>,
    },

    /// List running boxes
    Ls,

    /// Shut a box down
    Stop {
        /// Session id (see `cbox ls`)
        id: String,
    },

    /// Remove leftovers of boxes that died uncleanly
    Gc,
}

#[derive(Args)]
struct RunArgs {
    /// Whether the agent can write /work/.git
    ///
    /// ro (default): /work/.git is read-only in the box, so no commits.
    /// rw: the agent can commit, and host git will then run whatever it wrote
    /// into .git (hooks, config, commondir). Trusted tasks only; asks first.
    #[arg(long, value_name = "MODE", default_value = "ro")]
    git: GitMode,

    /// Don't ask before starting with --git rw (needed without a terminal)
    #[arg(short, long)]
    yes: bool,

    /// Allow private/LAN destinations (default: blocked inside the guest)
    #[arg(long)]
    lan: bool,

    /// Start sessions in DIR's devshell, as `nix develop` would
    ///
    /// The flake's devShells.<system>.default, or shell.nix without one. The
    /// box builds it when its first session starts, and its later sessions
    /// reuse it. auto: the devshell if DIR has one, and a plain shell if it
    /// has none or it fails to build. always: the devshell or no session at
    /// all. never: a plain shell, without first finding out whether DIR has
    /// a devshell. `--devshell` alone means always; CBOX_DEVSHELL sets it for
    /// every box.
    #[arg(
        long,
        env = "CBOX_DEVSHELL",
        value_name = "WHEN",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "always",
        default_value = "auto"
    )]
    devshell: Devshell,

    /// Install Claude Code's LSP plugins for the language servers a session has
    ///
    /// Before each session starts, cbox adds the plugin marketplaces the image
    /// names (Anthropic's and Astral's by default) and installs every LSP
    /// plugin whose server is on the session's PATH, the devshell's included:
    /// rust-analyzer, gopls, ty through uvx, and so on. Each server runs
    /// beside the agent and takes memory from the box, rust-analyzer up to
    /// several GiB on a big workspace. The first session waits up to 20s for
    /// the marketplaces (longer while its devshell builds) and starts without
    /// them if they don't come. CBOX_LSP=1 sets it for every box. [env:
    /// CBOX_LSP=]
    #[arg(long, overrides_with = "no_lsp")]
    lsp: bool,

    /// Don't install LSP plugins (the default; wins over CBOX_LSP)
    #[arg(long, overrides_with = "lsp")]
    no_lsp: bool,

    /// Pass host variable NAME into the box (repeatable)
    ///
    /// CLAUDE_CODE_OAUTH_TOKEN and ANTHROPIC_API_KEY are passed when set.
    #[arg(long, value_name = "NAME")]
    env: Vec<String>,

    /// vCPUs for this box [default: the image's microvm.vcpu, 4 unless set]
    #[arg(long, value_name = "N", env = "CBOX_CPUS", value_parser = size::parse_cpus)]
    cpus: Option<u32>,

    /// RAM for this box, e.g. 16G or 12288M; a bare number is MiB
    /// [default: the image's microvm.mem, 8G unless set]
    #[arg(
        long,
        visible_alias = "ram",
        value_name = "SIZE",
        env = "CBOX_MEM",
        value_parser = size::parse_mem
    )]
    mem: Option<u32>,

    /// Keep the session directory and disks after exit (debugging)
    #[arg(long)]
    keep: bool,

    /// Host directory to share at /work (default: $PWD)
    dir: Option<PathBuf>,

    /// Command to run in the box (default: a login shell)
    #[arg(last = true, value_name = "CMD")]
    cmd: Vec<String>,
}

fn main() -> ExitCode {
    sys::set_private_umask();
    if let Err(e) = proc::watch_signals() {
        eprintln!("cbox: {e:#}");
        return ExitCode::FAILURE;
    }

    let result = match Cli::parse().into_cmd() {
        Cmd::Run(a) => boot::run(a),
        Cmd::Attach { id, cmd } => commands::attach(id, cmd),
        Cmd::View { id } => commands::view(id),
        Cmd::Ls => commands::ls(),
        Cmd::Stop { id } => commands::stop(id),
        Cmd::Gc => commands::gc(),
    };

    // A signal preempts whatever else was going on, as the bash original's
    // `trap 'exit 130' INT TERM HUP` did. Cleanup has already run by here.
    if proc::interrupted() {
        return ExitCode::from(130);
    }
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cbox: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::path::Path;

    #[test]
    fn run_is_the_default_subcommand() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(Cli::into_cmd);
        assert!(matches!(parse(&["cbox", "run"]), Ok(Cmd::Run(_))));
        assert!(matches!(parse(&["cbox"]), Ok(Cmd::Run(_))));
        assert!(matches!(parse(&["cbox", "ls"]), Ok(Cmd::Ls)));

        for argv in [
            &["cbox", "/src/thing", "--", "claude", "-p"][..],
            &["cbox", "run", "/src/thing", "--", "claude", "-p"],
        ] {
            let Ok(Cmd::Run(a)) = parse(argv) else {
                panic!("expected a run for {argv:?}");
            };
            assert_eq!(a.dir.as_deref(), Some(Path::new("/src/thing")));
            assert_eq!(a.cmd, ["claude", "-p"]);
            assert_eq!(a.git, GitMode::Ro);
            assert!(!a.yes);
        }

        // --devshell takes its value only after `=`, so the directory after it
        // stays the directory. Not checked without the flag: CBOX_DEVSHELL in
        // the environment running the tests would decide that.
        let Ok(Cmd::Run(a)) = parse(&["cbox", "run", "--devshell", "/src/thing"]) else {
            panic!("expected a run");
        };
        assert_eq!(a.devshell, Devshell::Always);
        assert_eq!(a.dir.as_deref(), Some(Path::new("/src/thing")));
        for (arg, want) in [
            ("--devshell=never", Devshell::Never),
            ("--devshell=auto", Devshell::Auto),
            ("--devshell=always", Devshell::Always),
        ] {
            let Ok(Cmd::Run(a)) = parse(&["cbox", "run", arg]) else {
                panic!("expected a run for {arg}");
            };
            assert_eq!(a.devshell, want, "{arg}");
        }
        assert!(parse(&["cbox", "run", "--devshell=maybe"]).is_err());

        let Ok(Cmd::Run(a)) = parse(&["cbox", "run", "--cpus", "1", "--mem", "32G"]) else {
            panic!("expected a run");
        };
        assert_eq!((a.cpus, a.mem), (Some(1), Some(32768)));
        assert!(parse(&["cbox", "run", "--mem", "lots"]).is_err());
        let Ok(Cmd::Run(a)) = parse(&["cbox", "run", "--ram", "16G"]) else {
            panic!("expected a run");
        };
        assert_eq!(a.mem, Some(16384));
    }

    #[test]
    fn lsp_is_the_last_flag_then_cbox_lsp_then_off() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(Cli::into_cmd);
        // CBOX_LSP is passed in, not read: what the tests run in can't decide.
        for (env, args, want) in [
            (None, &[][..], Ok(false)),
            (None, &["--lsp"], Ok(true)),
            (None, &["--no-lsp"], Ok(false)),
            (None, &["--lsp", "--no-lsp"], Ok(false)),
            (None, &["--no-lsp", "--lsp"], Ok(true)),
            (Some("1"), &[], Ok(true)),
            (Some("1"), &["--no-lsp"], Ok(false)),
            (Some("1"), &["--lsp", "--no-lsp"], Ok(false)),
            (Some("yes"), &[], Ok(true)),
            (Some("0"), &[], Ok(false)),
            (Some("0"), &["--lsp"], Ok(true)),
            (Some("off"), &[], Ok(false)),
            (Some(""), &[], Ok(false)),
            (Some("maybe"), &["--no-lsp"], Ok(false)),
        ] {
            let argv: Vec<&str> = ["cbox"].iter().chain(args).copied().collect();
            let Ok(Cmd::Run(a)) = parse(&argv) else {
                panic!("expected a run for {args:?}");
            };
            assert_eq!(
                a.lsp(env.map(OsStr::new)),
                want,
                "CBOX_LSP={env:?} {args:?}"
            );
        }
        let Ok(Cmd::Run(a)) = parse(&["cbox"]) else {
            panic!("expected a run");
        };
        assert!(a.lsp(Some(OsStr::new("maybe"))).is_err());
    }

    #[test]
    fn a_subcommand_only_where_run_could_not_be() {
        let parse = |args: &[&str]| Cli::try_parse_from(args).map(Cli::into_cmd);
        // A subcommand's name first is the subcommand; anywhere else, with
        // run's options before it, it is the directory.
        assert!(matches!(
            parse(&["cbox", "attach", "abc"]),
            Ok(Cmd::Attach { .. })
        ));
        let Ok(Cmd::Run(a)) = parse(&["cbox", "--mem", "1G", "ls"]) else {
            panic!("expected a run");
        };
        assert_eq!(a.dir.as_deref(), Some(Path::new("ls")));
        let Ok(Cmd::Run(a)) = parse(&["cbox", "run", "ls"]) else {
            panic!("expected a run");
        };
        assert_eq!(a.dir.as_deref(), Some(Path::new("ls")));
        // Run's options and a subcommand don't mix.
        assert!(parse(&["cbox", "ls", "--mem", "1G"]).is_err());
        assert!(parse(&["cbox", "ls", "extra"]).is_err());
        Cli::command().debug_assert();
    }
}
