# Changelog

What changed in cbox, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/). cbox has no releases
yet, so everything is under Unreleased. Added, Changed, Fixed and Removed are
what a user notices; Internal is for changes to how cbox is built that don't
change what it does.

## Unreleased

### Added

- `--lsp` (or `CBOX_LSP=1`) installs Claude Code's LSP plugins for the
  language servers each session has on PATH, the devshell's included, from
  Anthropic's and Astral's marketplaces (`cbox.lsp.marketplaces`). The agent
  then gets a server's errors after each edit and an LSP tool. Off by default,
  since each server takes memory; a box's first session waits up to 20 s for
  the download.
- rust-analyzer checks the project in a target dir of its own
  (`$CARGO_TARGET_DIR/rust-analyzer`), so it and the agent's builds don't wait
  for each other's lock.
- `gh` is in the box. It gets no token unless one is passed with
  `--env GH_TOKEN`.
- `cbox.python`, on by default: ruff and uv in the image, and a note telling
  the agent that its Python has type annotations, is formatted with
  `ruff format` and typechecks under `uvx ty check`.
- Interactive shells have a one-line starship prompt that starts with the
  box's id.
- Sessions get the box's id, the one `cbox ls` lists, as `$CBOX_ID`.
- `cbox.editor`: an editor to install and make the box's `EDITOR` and
  `VISUAL`, which Claude Code opens a prompt in on Ctrl+G.
- The README shows how to fetch the token from a password manager only for
  `cbox run`, with a shell function on the host.

### Changed

- Claude Code no longer asks in every box whether to install an LSP plugin.
- cbox starts without `HOME` set, finding the home directory in the passwd
  entry instead of refusing.
- Errors such as "/dev/kvm is not usable by ..." name the user cbox actually
  runs as, from the passwd entry, rather than `$USER`.
- `cbox --help` shows both forms of usage, `cbox [OPTIONS] [DIR] [-- CMD...]`
  and `cbox <COMMAND>`; clap itself now makes `run` the default subcommand.

### Fixed

- A signal arriving just as a child exited could be forwarded to whatever
  process took over its pid. Child processes are now handled with duct, which
  waits without releasing the pid.

### Internal

- backends.md compares VM backends besides QEMU, on Linux and Apple
  silicon, with estimates of what each would change.
- test/vz-launch sketches a Virtualization.framework launcher for macOS,
  type-checked from Linux by its check.sh.
- test/libkrun-probe boots a box's own system under libkrun and
  cloud-hypervisor, in a box built with `cbox.kvm`.
- `test/darwin-probe/` checks on an Apple Silicon Mac what a macOS port would
  rest on (Apple's virtiofs, gvproxy, vfkit's vsock); `darwin-port.md` has the
  findings so far.
- cbox.persist.project is declared and implemented in nix/guest/persist.nix.
  Its bullet in the agent's CLAUDE.md now comes after the box's own.
- cbox.memoryGuard is declared and implemented in nix/guest/memory-guard.nix.
- cbox.rtk is declared and implemented in nix/guest/rtk.nix, all of what it
  adds to the box in one file.
- The Nix files are in nix/, the box's own in nix/guest/.
- The session's settings reach cred::write as one struct, as the box reads
  them.
- The box's own options are declared in nix/guest/options.nix, apart from
  nix/guest/default.nix, which implements them.
- The guest reads its total memory with sysinfo(2) instead of parsing
  /proc/meminfo.
- The command ssh hands the box is quoted by shlex, which only quotes what
  needs it.
- Tests get their temporary directories from tempfile, so they don't collide
  and clean up after a failure.
- `unsafe` code is forbidden in the workspace, so a new block fails the build.
- cbox has no `unsafe` code of its own: its system calls go through nix and
  std, and the guest's cargo cleanup gets a process group of its own instead
  of a session.
