//! cbox's side in the box. guest.nix runs each subcommand where it used to
//! run a shell script: it declares when and as whom, this does the work.
//! What it shares with cbox on the host (names, paths, formats) is
//! cbox-protocol's.

mod persist_global;

use std::env;
use std::process::ExitCode;

const USAGE: &str = "usage: cbox-guest persist-global";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["persist-global"] => persist_global::run(),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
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
