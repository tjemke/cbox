# Smoke test: what a box does for a session

The box's side of a session (what `cbox-setup` applies at boot, what
`cbox-enter` sets up before the command) is moving from shell in guest.nix
into `cbox-guest`, one piece at a time. This checks, end to end on a real
host, that a box still does what it did: each check boots one box with
`cbox DIR -- CMD`, the command leaves what it found in the shared directory,
and the host judges that and cbox's exit status. No token, no model.

What it covers: boot and the command's exit status and arguments, what
`/run/cbox` holds for sshd and `cbox-enter` and with which modes, `--env`,
`--git ro|rw`, `--devshell=always|auto` on a project without a devshell
and `always|auto|never` on one with a devshell that builds and one that
doesn't, cbox.memoryGuard's cap and scope, `--lsp` and what every box
seeds for it (no plugin suggestions, rust-analyzer's own target dir), `gh`, a
second box on the same directory being told it shares it, and
`persist.global` carrying a listed key to a later box and nothing unlisted,
in a settings file only the agent can read, `cbox.persist.project` keeping
Claude Code's sessions and bash history in the project, and `cbox.rust`'s
target dir: named for the rustc as before, on the box's own disk when
another box shares the directory, and cleaned up after 40 days unused.
A change that moves another piece into Rust adds the checks for it. Not
covered: `--lan`, since the agent can't read the egress filter, and probing
private addresses from a box depends on the host's network.

## Run it

On the host. It builds cbox and its image from a flake, with one
`persist.global` key so those checks have something to carry, and
`cbox.rust` and `cbox.persist.project` on in the image, which makes it an
image of its own: the first run builds it. Then it boots about ten boxes, a few
seconds to a minute each once the image is built. Kept settings go to a
scratch `XDG_STATE_HOME`, not yours.

1. The commit before a change, to know the checks hold there:

   ```sh
   test/guest-smoke/smoke.sh "git+file://$PWD?rev=COMMIT"
   ```

2. This working tree (`git+file:` takes uncommitted edits to tracked files
   along, not untracked ones):

   ```sh
   test/guest-smoke/smoke.sh
   ```

Both should end in `smoke: all passed`. A failure names the check, and
cbox's output for every box is in the log the run prints at the start.
