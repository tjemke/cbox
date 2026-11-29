# Smoke test: a session outlives a command that runs out of memory

What `cbox.memoryGuard` is for, checked end to end on a real host: a Bash
command that asks for more memory than the box has must not take the Claude
Code session with it, let alone the box.

Before it, every process of a session (claude, its tool shells, everything
they start) shared the ssh login's cgroup, the box had no swap, and nothing
was capped. A build that outgrew the box ended one of two ways: the kernel
killed the biggest process, often claude itself, or the guest stalled until
ssh's keepalive gave up after 45 s, and `cbox` printed nothing and exited 255.
That is what the boxes building phase-rs/phase did. NOTES.md §5 has the
diagnosis and the measurements.

`hog.py` makes this deterministic: it forks 64 MiB workers until together they
ask for 1.5 times the box's RAM. Every worker is smaller than claude, so
wherever they share a cgroup with it, claude is the kernel's first victim.
`smoke.sh` boots one box, has claude run `hog.py` with its Bash tool, and
judges the run by cbox's exit status, claude's answer, and the `hog.out` that
`hog.py` leaves in the project directory.

## Run it

On the host, with the token exported as for any box. Each run boots one 8 GiB
box (`MEM=12G` for another size) and takes a minute or two once the image is
built.

1. **Before**: the cbox you have installed, built from `4f5c6dd` (main as
   pushed):

   ```sh
   test/oom-smoke/smoke.sh
   ```

   Expect `FAIL`, with cbox exiting 137 (claude was OOM-killed) or 255 (the
   box stalled until ssh gave up, without a word from cbox). `hog.out` has the
   `cgroup:` line, `.../session-N.scope`, and `CLAUDE_CODE_TOOL_MEMORY_LIMIT:
   (unset)`; usually no `killed:` line, because the session was gone before
   hog.py could count.

2. **After**: this working tree, without touching your system's cbox.
   `git+file:` takes uncommitted edits to tracked files along:

   ```sh
   test/oom-smoke/smoke.sh nix run git+file://$PWD --
   ```

   This builds cbox and its image from cbox's own `flake.lock`, so the first
   run takes a while and a few GB, like any first build. Expect `PASS`:

   ```
   smoke: hog.out: cgroup: 0::/user.slice/user-1000.slice/user@1000.service/app.slice/claude-code-bash
   smoke: hog.out: CLAUDE_CODE_TOOL_MEMORY_LIMIT: 6197084160
   smoke: hog.out: box: 7958 MiB; asking for 187 x 64 MiB = 11968 MiB
   smoke: hog.out: killed: 90 of 187 workers
   smoke: claude answered: yes
   smoke: PASS: 90 workers were killed and the session went on
   ```

   The counts vary. What matters: the `claude-code-bash` cgroup, some
   workers killed, and claude still answering. Rebuilding your system with
   the change (`nix flake update cbox` for a `path:` input, then
   `nixos-rebuild`) and running plain `test/oom-smoke/smoke.sh` again checks
   the cbox you'll actually use, with your own `image.modules`.

## Optional: what each piece does

- **The backstop alone doesn't save claude.** With Claude Code's cap turned
  off, everything is back in one cgroup, now `user.slice` at 90%:

  ```sh
  CLAUDE_CODE_TOOL_MEMORY_LIMIT=none \
    test/oom-smoke/smoke.sh nix run git+file://$PWD -- --env CLAUDE_CODE_TOOL_MEMORY_LIMIT
  ```

  Expect `FAIL` with exit 137: the kernel acts within the slice and kills
  claude, the biggest process, but the box itself keeps answering (no 255).
  This is the case for any harness without a cap of its own.

- **What a box is set up with**, in one look:

  ```sh
  nix run git+file://$PWD -- "$(mktemp -d)" -- bash -c '
    cat /proc/self/cgroup; echo "limit=$CLAUDE_CODE_TOOL_MEMORY_LIMIT"
    systemctl --user show -p OOMPolicy "$(basename "$(cut -d: -f3 /proc/self/cgroup)")"
    systemctl show -p MemoryMax user.slice
    systemctl show -p MemoryMax -p OOMPolicy nix-daemon.service'
  ```

  Expect the shell in `.../app.slice/run-*.scope` with `OOMPolicy=continue`,
  the limit at the box's RAM minus max(2 GiB, 15%), and both caps at 90% of
  the box's RAM (shown in bytes).

- **The real thing**, about 15 minutes and a Rust toolchain download: the
  engine's test build from phase-rs/phase, the workload that brought the
  boxes down. In a box on a clone of it (`--mem 8G`), ask claude to run
  `cargo test -p phase-engine --lib --no-run`. Before: the box dies or
  freezes. After: cargo fails with `(signal: 9, SIGKILL: kill)` on the
  `phase-engine (lib test)` rustc, claude reports it, and per its notes
  suggests less parallelism or more memory.
