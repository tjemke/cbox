# cbox

A fresh NixOS microVM per session, one host directory mounted at `/work`, a
headed Chrome/Chromium on a virtual display, and Claude Code seeded for auto
mode. Exit the shell and the VM, its disks and its keys are deleted.

## Install

```nix
# your system flake
inputs.cbox.url = "path:/path/to/cbox"; # or wherever you keep it
# ...
imports = [inputs.cbox.nixosModules.default];
programs.cbox = {
  enable = true;
  image.modules = [
    ({pkgs, ...}: {
      microvm.mem = 12288; # default 8192, vcpu 4; or per box: cbox --mem 12G
      environment.systemPackages = [pkgs.nodejs];
    })
  ];
};
```

The first build makes an erofs image of the guest closure (Chrome, Chromium
and Mesa included), so it takes a while and a few GB. Later sessions reuse it.

With the module, the guest image is built from the nixpkgs your system is built
from, so every system update rebuilds it along with it: new Nix daemon, kernel
and claude-code. `programs.cbox.image.nixpkgs` takes any other nixpkgs instead,
such as `inputs.nixpkgs-unstable` on a stable host, or
`inputs.cbox.inputs.nixpkgs` for cbox's own `flake.lock`, which is what
`nix run` of this flake uses. QEMU and the rest of what cbox runs on the host
always come from your system's packages, so they keep up with it whichever
nixpkgs the guest is built from. `cbox run` warns once the guest's nixpkgs is
over 30 days old, since by then it has usually missed fixes for exactly what
stands between the agent and guest root. The date comes from nixpkgs' flake,
the input's own or your system's; a channel-based host has none, and gets no
warning.

claude-code releases faster than nixpkgs follows. To run a newer one without
moving the rest of the box, set `cbox.claudeCode.package` in a guest module,
e.g. to the claude-code of a fresher nixpkgs input.

## Use

```sh
claude setup-token                    # once, on the host; keep it in KeePassXC
export CLAUDE_CODE_OAUTH_TOKEN=...    # e.g. keepassxc-cli show -s -a Password db.kdbx claude

cbox ~/src/riftbound-proxy-studio -- claude   # or no `-- cmd` for a shell
cbox view        # second terminal: watch/drive DISPLAY=:99 over VNC
cbox attach      # another shell in the same box
cbox ls | stop ID | gc
```

To fetch the token only for the box that needs it, and leave it out of your
shell's environment, wrap `cbox` in a shell function on the host. The other
verbs don't need the token, so they skip the database:

```sh
cbox() {
  case ${1-} in
    attach|view|ls|stop|gc|help|-h|--help|-V|--version) command cbox "$@" ;;
    *) CLAUDE_CODE_OAUTH_TOKEN=${CLAUDE_CODE_OAUTH_TOKEN:-$(keepassxc-cli show -s -a Password ~/db.kdbx claude)} \
         command cbox "$@" ;;
  esac
}
```

Inside, `nix develop` works (the guest has a writable store overlay on a
scratch disk), downloaded Linux binaries run via nix-ld, and
`~/.claude/CLAUDE.md` tells the agent all of this. `nixpkgs#…` in the box is
the nixpkgs the image was built from: its source is in the image (about 200 MB
before compression), so it needs no download and matches what is installed.
`nixpkgs/nixpkgs-unstable#…` still fetches the newest.

Sessions start in the project's devshell when it has one: its flake's
`devShells.<system>.default`, or its `shell.nix` without one. Unlike
`nix develop`, it never falls back to the flake's default package, since
entering that can mean building the whole project first, and it doesn't write
`flake.lock`. The box evaluates and builds the devshell itself, as the agent,
so nothing from the project runs on the host. The first session waits for it
with Nix's progress on screen, and the box's later sessions (`cbox attach`)
reuse it. Every box starts with an empty store, though, so each new box
fetches it again, and finding out whether a flake has a devshell at all means
fetching its inputs. A flake's `nixConfig`, such as an extra binary cache,
doesn't apply, because the agent isn't a trusted Nix user, so anything only
that cache has gets built in the box.

`--devshell=WHEN` takes `auto` (the default), `always` or `never`:

- `auto` uses the devshell when the project has one. A project without one,
  or whose devshell doesn't evaluate or build, gets a plain shell, the latter
  under Nix's error, so there is a shell to fix it from.
- `always` (what `--devshell` alone means) starts no session without the
  devshell, for runs such as `cbox --devshell -- claude -p ...` that must not
  quietly run without it.
- `never` starts a plain shell without looking. On a project with a
  `flake.nix` but no devshell, that saves fetching the flake's inputs in
  every new box just to find out.

`CBOX_DEVSHELL` sets it for every box, `--devshell=WHEN` for one.

`cbox.editor = pkgs.helix;` in a guest module installs an editor and makes it
the box's `EDITOR` and `VISUAL`: Claude Code's Ctrl+G opens a prompt in it,
and git uses it too. The default is NixOS's nano.

Interactive shells have a one-line [starship](https://starship.rs) prompt: the
box's id as `cbox ls` lists it (also in `$CBOX_ID`), the directory, git, a ❄️
in the devshell and how long a slow command took, with no Nerd Font symbols.
Each of cbox's settings is a default, so `programs.starship.settings` in a
guest module replaces them key by key, and `programs.starship.enable = false;`
brings back NixOS's own prompt.

python3 is always in the box. `cbox.python`, on by default, adds ruff and uv,
and a note in the agent's `~/.claude/CLAUDE.md`: the Python it writes, scripts
included, has type annotations (ruff's `ANN` rules check them), is formatted
with `ruff format` and typechecks under `uvx ty check`, unless the project
configures other tools. ty comes from PyPI rather than nixpkgs, which lags far
behind it (0.0.91 against 1.2.0 as of this writing): the first `uvx ty` in a box
downloads it. `cbox.python.packages` takes another list;
`cbox.python.enable = false;` drops ruff, uv and the note, but not python3.

For Rust, `cbox.rust.enable = true;` in a guest module puts a toolchain in the
image (cargo, rustc, clippy, rustfmt and a C compiler to link with, from the
image's nixpkgs), so a box doesn't fetch several hundred MiB into its empty
store before it can build. `cbox.rust.packages` takes another list, or an empty
one when your projects' devshells bring their own. Off, which is the default,
the image has none of it.

With it on, cargo in a box builds in `.cbox/target/<rustc>/` (one directory
per rustc, the devshell's when there is one) instead of the project's
`target/`, which stays the host's. Boxes on the same project, one after
another, pick up each other's builds there. The host and a box would not: cargo
fingerprints a crates.io dependency by the absolute path of its source, which
is under each side's own `~/.cargo`, but names the files it writes the same on
both sides, so each would rebuild every dependency after the other had. A box
started while another box has the project open builds on its own disk instead
(see above). `CARGO_TARGET_DIR`, set through `--env` or by the devshell, wins
over all of this, as it wins over a project's `build.target-dir`;
`cbox.rust.targetDir = null;` turns it off. Pointing a host shell at a
directory in `.cbox/target` works, as long as it uses the same rustc.

Nothing in cargo cleans a target dir, and each new rustc, as after an image
update, starts a full set of builds next to the old one. So a box deletes a
rustc's directory once no session has started with it for 30 days
(`cbox.rust.targetRetentionDays`, `null` to keep everything), and only when no
other box had the project open as it started. A host shell using one of these
directories doesn't count. Deleting `.cbox/target` is always safe while no box
is running on the project.

`--lsp` gives Claude Code language servers for the session's languages. Before
each session, cbox adds the plugin marketplaces in `cbox.lsp.marketplaces`
(Anthropic's and Astral's) and installs every LSP plugin whose server is on the
session's PATH, the devshell's included: rust-analyzer, gopls, pyright,
typescript-language-server, ty through uvx and so on. The agent then gets the
server's errors after each edit without asking, and an LSP tool for definitions,
references and types. It only installs plugins; the servers come from the
image or the devshell. `CBOX_LSP=1` sets it for every box, `--no-lsp` turns it
off again for one.

It costs memory: each server runs beside the agent, and rust-analyzer took
800 MiB on a small workspace and takes several GiB on a big one. It also costs
a little time. The marketplaces download, all at once, while the rest of the
session is set up: about 6 s in a box's first session, which waits for them up
to 20 s (`cbox.lsp.waitSeconds`), or as long as its devshell takes to build if
that is longer. Past that it starts without the plugins, and the download
carries on for the box's later sessions. A later session adds about half a
second. A plugin installed after Claude Code has started does nothing for that
session, which is why the session waits.

Without `--lsp`, Claude Code no longer suggests these plugins, which it did in
every box since each starts with a new `~/.claude.json`. rust-analyzer, whoever
starts it, checks the project in a target dir of its own
(`$CARGO_TARGET_DIR/rust-analyzer`, from a `rust-analyzer.toml` in the agent's
`~/.config`), so it and the agent's builds don't wait for each other's lock.
A marketplace's plugins run in the box as the agent, so list only ones you
trust.

[rtk](https://github.com/rtk-ai/rtk) is installed with its Claude Code hook,
so Bash output (git, cargo, test runners, grep, …) is condensed before it
reaches the agent's context. `rtk gain` inside the box shows the savings. The
hook rewrites commands (`git status` becomes `rtk git status`) and approves
nothing your own permission rules don't already allow. Auto mode reviews the
command as the agent wrote it, though, not the rewrite that runs. And when one
response holds several Bash calls that rtk rewrites, Claude Code refuses all
but the first until the agent sends them again, which costs a round trip. Turn
it off with `cbox.rtk.enable = false;` in a guest module.

Since 1.0, rtk's default build links a compression engine under BUSL-1.1, which
nixpkgs counts as unfree. cbox installs the Apache-2.0 edition upstream ships as
rtk-oss instead: the same rtk without the engine (`nix/rtk-oss.nix`). It keeps the
hook and every command filter, and drops only what cbox doesn't set up:
compressing the output of the agent's Read and MCP tools, and pipelines. For
the full edition, set `cbox.rtk.package = pkgs.rtk;` and
`nixpkgs.config.allowUnfreePackages = ["rtk"];` in a guest module.
cache.nixos.org has neither edition, so rtk is built locally, which takes a few
minutes.

The display has OpenGL, EGL and Vulkan, rendered on the CPU by Mesa's llvmpipe
and lavapipe, so GUIs that need GL start there. Chrome blocklists llvmpipe and
only uses it for WebGL with `--ignore-gpu-blocklist`. There is deliberately no
virtio-gpu/virgl device: it would be faster, but it hands the guest's GL stream
to a renderer on the host. Mesa and its LLVM add about 800 MiB to the image;
`hardware.graphics.enable = false;` in a guest module drops them.

A box gets 4 vCPUs and 8 GiB unless you say otherwise. `--cpus 12 --mem 32G`
(or `--ram 32G`) sizes one box; `CBOX_CPUS` and `CBOX_MEM` in your environment
do the same for every box started from it (a flag still wins). `microvm.vcpu`/`microvm.mem` in a
guest module change the default instead. None of these rebuild the image, which
is the same whatever the size: the runner reads the size when the box starts.

A box has no swap, so a build that outgrows its memory used to stall the whole
guest, and once ssh gave up on it, `cbox` lost the box with a bare exit 255.
`cbox.memoryGuard` (on by default) keeps that to the command at fault. Each
session runs in a scope of its own under the agent's systemd user manager.
Claude Code runs its Bash commands in a cgroup capped at the box's memory minus
max(2 GiB, 15%), and the agent learns which command was killed and why.
`user.slice` and in-box Nix builds are each capped at 90% as a backstop for
other harnesses. `cbox --env CLAUDE_CODE_TOOL_MEMORY_LIMIT` passes a cap of
your own (`none` turns it off). `test/oom-smoke/` checks all of this on your
host. If a box is lost anyway, `cbox` now says so, with the end of its console.

Options: `--git rw` (let the agent commit, see below), `--lan` (allow private
addresses), `--env NAME` (pass another host variable), `--keep` (keep the
session dir and logs in `$XDG_RUNTIME_DIR/cbox/<id>` for debugging).

`gh` is in the box, since Claude Code uses it for anything on GitHub: issues,
PR reviews, CI logs (`gh run view --log-failed`). It needs a token for all of
it, even on public repositories, and cbox passes none by default. To give it
one, `cbox --env GH_TOKEN` with a fine-grained token that can only read. The
agent can read the token, and with `--git ro` the token is what limits it: one
that can write could open pull requests or comment through the API.

Several boxes can have the same directory open, but file locks don't reach
from one to another: virtiofsd offers none, so a lock taken in a box holds only
inside it, and the host's locks never reach a box either. Whatever locks files
in the project to keep two runs apart, such as cargo with its target dir,
doesn't keep two boxes apart. `cbox` says so when it starts a box on a
directory another box has open, the same one or one in or around it, and tells
the box, which `cbox.rust` uses to build somewhere of its own.

## Keeping state between boxes

Nothing carries over by default. Everything below is opt-in.

Settings every box starts with, declared in a guest module and merged into the
box's `~/.claude/settings.json` (lists, such as hooks, add up with rtk's):

```nix
image.modules = [{cbox.claudeCode.settings.model = "opus";}];
```

`persist.project`: sessions, kept in the project. With
`cbox.persist.project.sessions = true;` in a guest module, Claude Code's
transcripts, project memory, todos, plans, `/rewind` checkpoints and prompt
history live in `.cbox/` in the shared directory, so the next box on that
directory can `claude --continue` or `--resume`.
`cbox.persist.project.shellHistory = true;` keeps bash history there too, and
`cbox.persist.project.dir` moves it. The directory ignores itself in git. This
adds no new way from one box to the next, since the agent can already write
anything in the shared directory, but transcripts hold whatever the agent saw,
so treat `.cbox/` like a log.

`persist.global`: chosen settings, kept on the host for every later box,
whatever its project. `programs.cbox.persist.global` lists top-level keys of
the guest's `~/.claude/settings.json` and `~/.claude.json` to carry over, so a
`/model` or `/config` choice made in one box sticks:

```nix
programs.cbox.persist.global = {
  settings = ["model"];                     # what /model sets
  claudeJson = ["theme" "editorMode"];      # what /config sets
};
```

When a box's session ends, cbox reads those keys out of the box and keeps them
in `$XDG_STATE_HOME/cbox/persist-global.json` (default `~/.local/state`); later
boxes get them through fw_cfg, on top of `cbox.claudeCode.settings`. Only what
changed in a box is written back, so two boxes don't undo each other. Unlike
`persist.project`, this is a new channel between boxes on unrelated projects,
into files Claude Code takes hooks and helper commands from, so the host
filters on the way out: listed keys only, string/number/boolean values only,
and keys that hold a command even as a string (`apiKeyHelper` and the like) are
refused at build time. That is also why it is a host option and the other a
guest one: the filter has to run where the agent can't reach it. It is the
only part with Rust behind it: listing any key builds cbox with its
`persist-global` feature, which links the `cbox-persist-global` crate
(`crates/cbox-persist-global`). Without it, the binary doesn't have that
code. With `mkCbox`, pass
`persist.global = {settings = [...]; claudeJson = [...];}`.

## What the agent can reach

Files: only the shared directory, through an unprivileged virtiofsd in its
namespace sandbox (pivot_root into the directory; `--sandbox=none` would allow
symlink escapes). The guest boots from an image of its own closure, not your
`/nix/store`. cbox refuses to share `$HOME` or any parent of it.

Network: passt with no inbound forwards and `--no-map-gw`, so the host's
loopback services (Syncthing's API on 127.0.0.1:8384, for one) are unreachable.
IPv4 only. Private/LAN ranges are rejected by nftables inside the guest, where
the agent has no root. That part is defence in depth, not a host-enforced
boundary.

DNS is the exception to the LAN rule. Queries to 169.254.1.1 are forwarded by
passt, on the host, to the host's own first resolver — so if that resolver is a
LAN or corporate one, the box resolves internal names and can use DNS as a
side channel even without `--lan`. The guest's nftables sees only the
169.254.1.1 destination and cannot filter on where it lands.

Secrets: the token travels as a QEMU fw_cfg file, never in argv, and ends up
in the guest's environment. The agent can read it. Revoke it if a session
worries you.

Kernel: unprivileged user namespaces are off in the guest, since "root in a
namespace" is where most kernel privilege escalations start. Nix's build
sandbox needs them, so in-box `nix build`s run unsandboxed: impure, but as
`nixbld` users with no more access than the agent. `cbox.nixSandbox = true`
turns both back on. Root in the guest would undo the guest-side protections
(`--git ro`, the LAN block), so this leans towards the smaller kernel
surface.

In the same spirit, the guest's virtualization device nodes (`/dev/vhost-vsock`,
`/dev/vhost-net`, `/dev/kvm`) are locked to root rather than left at systemd's
world-accessible defaults: the box runs under the host's KVM, but nothing the
guest itself runs needs these, and leaving them open would hand the agent more
guest-kernel surface for no gain. Set `cbox.kvm = true;` in a guest module to
give the agent `/dev/kvm` back, for running VM tests or emulators inside the box
where the host allows nested virtualization.

## The shared directory is the attack surface

Anything on the host that executes content from the shared directory is a way
out.

- `.git`: hooks and config (`core.fsmonitor` runs on every `git status`) execute
  on the host. Default `--git ro` makes `/work/.git` a read-only mount point
  that can't be written, renamed or replaced. `--git rw` has no guards: they are
  whack-a-mole (`.git/commondir` alone redirects where config is read from), so
  only use it for tasks you'd trust on the host. cbox says so and asks before
  booting; `--yes` skips the question, and without a terminal it is required.
- Commit plans: with `--git ro`, an agent asked to commit writes
  `commit-plan.sh` instead. It replays the agent's commits onto your index and
  HEAD after checking that they add up to the working tree. It is agent-written
  code for you to run on the host, so read it first; `git status` and
  `git diff` show what the commits will add up to.
- Submodules: their working trees are writable, and host `git status` reads
  their `.git`. cbox warns and suggests `git -c diff.ignoreSubmodules=all status`.
- Anything else you run from the tree afterwards: `nix develop`, npm scripts,
  editor workspace config. Review the diff first.

## Status

Evaluated, not booted: the whole closure instantiates for x86_64 and aarch64
against nixos-unstable, the host module evaluates, and the host CLI (`crates/`,
Rust + clap) builds clean under `cargo clippy -- -D warnings` with its unit
tests passing. No KVM was available to boot a real guest. If the first boot
misbehaves, run with `--keep` and read `console.log`, `virtiofsd.log` and
`passt.log`.

`NOTES.md` has the findings from debugging the first real session — a passt DNS
misconfiguration that sent every guest lookup to the host's `127.0.0.1:53` — plus
the passt DNS model and the caveats found along the way. Read it before touching
the `passt` invocation. That one is fixed and the fix is confirmed:
`test/passt-dns/probe.sh` exercises passt's DNS path with a fake guest over its
qemu socket, so it needs neither KVM nor root, and `./probe.sh repro` reproduces
the original `ENOTIMP` end to end.
