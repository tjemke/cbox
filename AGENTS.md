# Working on cbox

## What goes where

Nix declares: options, packages, systemd units, tmpfiles, the image. Rust
does anything with logic in it, on the host in `cbox` and in the box in
`cbox-guest`, one binary with a subcommand per job. Shell is left only where
bash itself is the point, such as sourcing a devshell's `env.sh`, and stays a
few lines that call into Rust for the rest. Don't add logic to a
`writeShellScript` in a .nix file; give it a subcommand.

## What the host and the box share

Anything the host and the box both have to agree on (`cred/` entries, paths
one side runs or reads in the other, stream formats) is defined once, in
`cbox-protocol`, for the Rust on both sides to use. What crosses while a box
runs (paths cbox runs over ssh, the readiness file) must keep working with
an older box, since a running box keeps its image across a host upgrade: add
rather than change, and give a changed meaning a new name. What crosses at
boot (`cred/`) is read by an image from the same build as the host binary,
so its format can change, both sides in one commit.

## Configuring the binaries from Nix

How a value from the Nix side reaches a Rust binary depends on what it is:

- Values that vary per session (devshell mode, git mode, `--env`) reach the
  guest at boot through fw_cfg (`cred/`), never through anything built.
- Values fixed when the package or image is built go in at runtime, through
  the wrapper (`wrapProgram --set` or `--add-flags`), or a JSON file in the
  store for anything structured. The binary stays one derivation that builds
  and tests the same whatever the options, and its code takes settings as
  input, so tests can cover more than one.
- Compile in only what should remove code: a Cargo feature, like
  `persist-global`, which leaves `cbox-persist-global` unlinked without it.
  Don't bake plain values in with `env!()` or a generated source file.

## Commits

One logical change per commit, each of which builds and evaluates on its own.
Subjects are lowercase and imperative, prefixed with the area they touch
(`guest:`, `run:`), or with none when a change cuts across areas. The body says
why, wrapped at 72 columns. End each message with the co-author trailer your
harness asks for.

Each commit adds its own entry to CHANGELOG.md, under Unreleased: in Added,
Changed, Fixed or Removed for what a user would notice, in Internal for the
rest. One line or two, saying what changed for them rather than how. A fix
for something broken since the last release adds no entry: the breakage
never reached a user, and the entry of the change that broke it already
says what they get.

Inside a cbox, `/work/.git` is read-only unless the session was started with
`--git rw`, so you can't commit. When asked to commit there, write a commit plan
instead, and the maintainer runs it on the host:

- `commit-plan.sh` at the repo root, untracked. If an older plan is there and
  its commits aren't in `git log` yet, ask before replacing it.
- It pins the base commit, and stops if HEAD has moved or the index has staged
  changes.
- Each commit's patch and message go inline, in quoted heredocs.
- It replays the whole series on a scratch index (`GIT_INDEX_FILE`) and commits
  nothing unless the result matches the working tree. Then it runs
  `git apply --cached` and `git commit -F` for each commit. It writes only the
  index and HEAD, never the working tree.
- Test it before handing it over: run it in a `git clone /work` with the
  working-tree files copied in, check that it reproduces your commits, and
  check that it refuses a tree edited since.

The maintainer runs it on their host, so keep it plain enough to read.
