#!/usr/bin/env bash
# Does a box still do for a session what it did? Each check boots one box
# with `cbox DIR -- CMD`, which needs no token and no model: the command
# leaves what it found in the shared directory, and the host judges that
# and cbox's exit status.
#
# Run on the host:
#
#   test/guest-smoke/smoke.sh [FLAKE]
#
# FLAKE is the cbox to test, the checkout this script is in by default
# (git+file: takes uncommitted edits to tracked files along). Give
# `git+file://$PWD?rev=COMMIT` to test a commit. It builds that cbox with
# mkCbox: one persist.global key, so the persist-global checks have
# something to carry, and an image with cbox.rust and cbox.persist.project
# on. Settings kept for later boxes go to a scratch XDG_STATE_HOME, not
# yours.
#
# Exits 0 when every check passes, 1 otherwise. Files are kept either way.
set -u

here=$(cd "$(dirname "$0")" && pwd)
flake=${1:-git+file://$(git -C "$here" rev-parse --show-toplevel)}
key=cboxSmokeKey

echo "smoke: building cbox from $flake"
out=$(SMOKE_FLAKE=$flake nix build --no-link --print-out-paths --impure --expr '
  let
    f = builtins.getFlake (builtins.getEnv "SMOKE_FLAKE");
  in
    f.lib.mkCbox {
      pkgs = f.inputs.nixpkgs.legacyPackages.${builtins.currentSystem};
      persist.global.settings = ["'"$key"'"];
      image.modules = [{
        cbox.rust.enable = true;
        cbox.persist.project.sessions = true;
        cbox.persist.project.shellHistory = true;
      }];
    }
') || { echo "smoke: build failed" >&2; exit 2; }
cbox=$out/bin/cbox

# Not under $HOME: cbox refuses to share $HOME or anything containing it.
scratch=$(mktemp -d "${TMPDIR:-/tmp}/cbox-guest-smoke.XXXXXX")
dir=$scratch/project
log=$scratch/cbox.log
mkdir "$dir"
git -C "$dir" init -q
export XDG_STATE_HOME=$scratch/state
echo "smoke: project $dir, log $log"

failed=0
pass() { echo "smoke: PASS: $1"; }
fail() { echo "smoke: FAIL: $1"; failed=1; }
# expect WHAT GOT WANT
expect() {
  if [ "$2" = "$3" ]; then pass "$1"; else fail "$1: wanted '$3', got '$2'"; fi
}

# One box: cbox's arguments, then -- and the command. Its output goes to the
# log; what it found, to files in $dir.
box() {
  rm -f "$dir"/*.out
  echo "=== cbox $*" >> "$log"
  "$cbox" "$@" < /dev/null >> "$log" 2>&1
}
# What the box left in $dir/$1, or nothing.
found() { cat "$dir/$1" 2>/dev/null; }
# yes or no: whether the command succeeds.
holds() { if "$@"; then echo yes; else echo no; fi; }

# --- boot, exit status, the command's own arguments ---------------------------

weird="it's \$(id) \`id\` \\ a  b
second line"
box "$dir" -- sh -c '
  echo up > /work/boot.out
  printf %s "$1" > /work/arg.out
  if [ -e /run/cbox/shared ]; then echo shared; else echo alone; fi > /work/alone.out
' sh "$weird"
rc=$?
if [ "$rc" -eq 0 ] && [ "$(found boot.out)" = up ]; then
  pass "a box boots and runs the command"
else
  fail "a box boots and runs the command (cbox exited $rc)"
fi
expect "the command's arguments arrive as given" "$(found arg.out)" "$weird"
expect "a box alone on its directory isn't told it shares it" "$(found alone.out)" alone

box "$dir" -- sh -c 'exit 3'
expect "cbox exits with the command's status" "$?" 3

# --- --env ---------------------------------------------------------------------

export CBOX_SMOKE_VAL="$weird"
box --env CBOX_SMOKE_VAL "$dir" -- sh -c 'printf %s "$CBOX_SMOKE_VAL" > /work/env.out'
expect "--env passes a value as it is" "$(found env.out)" "$weird"

# --- --git ---------------------------------------------------------------------

probe_git='if touch /work/.git/cbox-smoke 2> /dev/null; then echo writable; else echo read-only; fi > /work/git.out'
box "$dir" -- sh -c "$probe_git"
expect "/work/.git is read-only by default" "$(found git.out)" read-only
box --git rw --yes "$dir" -- sh -c "$probe_git"
expect "--git rw makes /work/.git writable" "$(found git.out)" writable
rm -f "$dir/.git/cbox-smoke"

# --- --devshell, on a directory without one --------------------------------------

box --devshell=always "$dir" -- sh -c 'echo ran > /work/devshell.out'
rc=$?
if [ "$rc" -ne 0 ] && [ -z "$(found devshell.out)" ]; then
  pass "--devshell=always starts no session without a devshell"
else
  fail "--devshell=always starts no session without a devshell (cbox exited $rc)"
fi
box --devshell=auto "$dir" -- sh -c 'echo ran > /work/devshell.out'
expect "--devshell=auto starts a plain shell without one" "$(found devshell.out)" ran

# --- what setup leaves in /run/cbox, for sshd and cbox-enter ------------------------

box --devshell=auto "$dir" -- sh -c '
  cd /run/cbox
  stat -c "%n %a %U" . ssh_host_ed25519_key authorized_keys env id devshell devshell-mode \
    > /work/run.out 2>&1
  cat devshell-mode > /work/mode.out
  echo "$CBOX_ID" > /work/id.out
'
expect "/run/cbox has what it had, as it had it" "$(found run.out)" ". 755 root
ssh_host_ed25519_key 600 root
authorized_keys 644 root
env 400 agent
id 644 root
devshell 700 agent
devshell-mode 644 root"
expect "cbox-enter is told the devshell mode" "$(found mode.out)" auto
case $(found id.out) in
  project-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]) pass "the session has the box's id, for the prompt" ;;
  *) fail "the session has the box's id, for the prompt: got '$(found id.out)'" ;;
esac

# --- a project with a devshell ------------------------------------------------------
#
# One that needs nothing the image doesn't have: its builder is the image's
# own bash, from the nixpkgs the image was built from (`outputs` because
# print-dev-env writes to each of them).

ds=$scratch/devshell-project
mkdir "$ds"
cat > "$ds/shell.nix" <<'NIX'
let pkgs = import <nixpkgs> {}; in
derivation {
  name = "cbox-smoke-shell";
  system = builtins.currentSystem;
  outputs = ["out"];
  builder = "${pkgs.bash}/bin/bash";
  args = ["-c" "echo > $out"];
  CBOX_SMOKE_DEVSHELL = "from the devshell";
  shellHook = "export CBOX_SMOKE_HOOK=ran";
}
NIX
probe_devshell='
  printf "%s|%s|" "${CBOX_SMOKE_DEVSHELL:-none}" "${CBOX_SMOKE_HOOK:-none}" > /work/ds.out
  if [ "$SHELL" = "$(getent passwd "$(id -un)" | cut -d: -f7)" ]; then echo login; else echo "$SHELL"; fi >> /work/ds.out
'
rm -f "$ds/ds.out"
box --devshell=auto "$ds" -- sh -c "$probe_devshell"
expect "--devshell=auto enters the devshell, shellHook and all, with the login shell as SHELL" \
  "$(cat "$ds/ds.out" 2> /dev/null)" "from the devshell|ran|login"
rm -f "$ds/ds.out"
box --devshell=never "$ds" -- sh -c "$probe_devshell"
expect "--devshell=never leaves it out" "$(cat "$ds/ds.out" 2> /dev/null)" "none|none|login"

cp "$ds/shell.nix" "$ds/shell.nix.good"
echo "this is not nix (" > "$ds/shell.nix"
rm -f "$ds/ran.out"
box --devshell=always "$ds" -- sh -c 'echo ran > /work/ran.out'
rc=$?
expect "--devshell=always starts no session when the devshell doesn't build" \
  "$rc,$(cat "$ds/ran.out" 2> /dev/null)" "1,"
box --devshell=auto "$ds" -- sh -c 'echo ran > /work/ran.out'
expect "--devshell=auto starts a plain shell when it doesn't build" "$(cat "$ds/ran.out" 2> /dev/null)" ran
mv "$ds/shell.nix.good" "$ds/shell.nix"

# --- cbox.memoryGuard ---------------------------------------------------------------

box "$dir" -- sh -c '
  total=$(( $(awk "/^MemTotal:/ { print \$2 }" /proc/meminfo) * 1024 ))
  reserve=$(( total * 15 / 100 ))
  [ "$reserve" -ge $(( 2 << 30 )) ] || reserve=$(( 2 << 30 ))
  [ "$CLAUDE_CODE_TOOL_MEMORY_LIMIT" = $(( total - reserve )) ] && echo cap > /work/cap.out
  grep -q "user@$(id -u)\.service" /proc/self/cgroup && echo scope > /work/scope.out
'
expect "the tool memory cap is total - max(2 GiB, 15%)" "$(found cap.out)" cap
expect "the session runs in a scope under the agent's user manager" "$(found scope.out)" scope
export CLAUDE_CODE_TOOL_MEMORY_LIMIT=none
box --env CLAUDE_CODE_TOOL_MEMORY_LIMIT "$dir" -- sh -c 'printf %s "$CLAUDE_CODE_TOOL_MEMORY_LIMIT" > /work/cap.out'
unset CLAUDE_CODE_TOOL_MEMORY_LIMIT
expect "a cap passed in with --env wins" "$(found cap.out)" none

# --- LSP plugins, and what they build on --------------------------------------------
#
# --lsp needs GitHub. The image has no language server of its own but uvx
# (cbox.python), so Astral's plugin is the one it can tell will be installed.

probe_lsp='
  claude plugin list --json > /work/plugins.out 2> /dev/null
  jaq -r ".lspRecommendationDisabled" "$HOME/.claude.json" > /work/suggest.out
  cat "$HOME/.config/rust-analyzer/rust-analyzer.toml" > /work/ra.out
  stat -c %U "$HOME/.config" > /work/config-owner.out
  gh --version > /dev/null && echo gh > /work/gh.out
'
box "$dir" -- sh -c "$probe_lsp"
expect "Claude Code doesn't suggest LSP plugins" "$(found suggest.out)" true
expect "rust-analyzer gets a target dir of its own" "$(found ra.out)" "[cargo]
targetDir = true"
expect "~/.config stays the agent's" "$(found config-owner.out)" agent
expect "gh is in the box" "$(found gh.out)" gh
expect "without --lsp, no LSP plugins are installed" \
  "$(holds grep -q astral@astral-sh "$dir/plugins.out")" no
box --lsp "$dir" -- sh -c "$probe_lsp"
expect "--lsp installs the plugins for the servers on PATH" \
  "$(holds grep -q astral@astral-sh "$dir/plugins.out")" yes

# --- two boxes on one directory ----------------------------------------------------

rm -f "$dir/a-up" "$dir/a-stop"
box "$dir" -- sh -c 'touch /work/a-up; while [ ! -e /work/a-stop ]; do sleep 1; done' &
first=$!
for _ in $(seq 300); do
  [ -e "$dir/a-up" ] && break
  kill -0 "$first" 2> /dev/null || break
  sleep 1
done
if [ -e "$dir/a-up" ]; then
  box "$dir" -- sh -c '
    if [ -e /run/cbox/shared ]; then echo shared; else echo alone; fi > /work/shared.out
    case $CARGO_TARGET_DIR in
      "$HOME"/.cache/cbox/cargo-target/*) echo own-disk ;;
      *) echo "$CARGO_TARGET_DIR" ;;
    esac > /work/shared-target.out
  '
  expect "a second box on a directory is told it shares it" "$(found shared.out)" shared
  expect "a second box builds on its own disk" "$(found shared-target.out)" own-disk
else
  fail "a second box on a directory is told it shares it: the first box never came up"
fi
touch "$dir/a-stop"
wait "$first"

# --- cbox.persist.project ----------------------------------------------------------

box "$dir" -- sh -c '
  mkdir -p ~/.claude/todos && echo kept > ~/.claude/todos/smoke
  echo "{\"display\": \"smoke\"}" >> ~/.claude/history.jsonl
  readlink ~/.claude/todos > /work/link.out
  printf %s "$HISTFILE" > /work/histfile.out
'
expect "sessions: ~/.claude/todos is kept in the project" "$(found link.out)" /work/.cbox/claude/todos
expect "shellHistory: bash history is kept in the project" "$(found histfile.out)" /work/.cbox/bash_history
expect "the project's state directory ignores itself" "$(cat "$dir/.cbox/.gitignore" 2> /dev/null)" "*"
box "$dir" -- sh -c '
  cat ~/.claude/todos/smoke > /work/todo.out
  grep -c smoke ~/.claude/history.jsonl > /work/history.out
'
expect "a later box has the todos" "$(found todo.out)" kept
expect "a later box has the prompt history" "$(found history.out)" 1

# --- cbox.rust ----------------------------------------------------------------------
#
# Three directories as earlier rustcs would have left them: one no session
# has used for 40 days, one used yesterday, and one without .cbox-used,
# which isn't cbox's. Only the first goes.

target=$dir/.cbox/target
mkdir -p "$target/stale" "$target/recent" "$target/foreign"
touch -d '40 days ago' "$target/stale/.cbox-used"
touch -d '1 day ago' "$target/recent/.cbox-used"
box "$dir" -- sh -c '
  printf %s "$CARGO_TARGET_DIR" > /work/target.out
  printf "%s\n" "$(rustc -vV)" | sha256sum | cut -c1-16 > /work/key.out
  # The deleting goes on in the background; give it a minute.
  for _ in $(seq 60); do
    ls -d /work/.cbox/target/.trash-* > /dev/null 2>&1 || break
    sleep 1
  done
'
rustc_key=$(found key.out)
expect "cargo builds in .cbox/target, named for the rustc" "$(found target.out)" "/work/.cbox/target/$rustc_key"
expect "the session's target dir is marked used" \
  "$(holds test -n "$rustc_key" -a -e "$target/$rustc_key/.cbox-used")" yes
expect "a target dir unused for 40 days is deleted" \
  "$(holds sh -c '[ -e "$1/stale" ] || ls -d "$1"/.trash-* > /dev/null 2>&1' sh "$target")" no
expect "recent target dirs, and ones that aren't cbox's, stay" \
  "$(holds test -e "$target/recent" -a -e "$target/foreign")" yes

# --- persist.global ----------------------------------------------------------------
#
# The image's jaq edits settings.json in the box. Only $key is listed, so
# only it may come back.

box "$dir" -- sh -c '
  f=$HOME/.claude/settings.json
  [ -e "$f" ] || echo "{}" > "$f"
  jaq ".'"$key"' = \"carried\" | .cboxSmokeUnlisted = \"left\"" "$f" > "$f.new" && mv "$f.new" "$f"
'
store=$XDG_STATE_HOME/cbox/persist-global.json
grep -q "$key" "$store" 2> /dev/null
expect "persist.global keeps a listed key on the host" "$?" 0
grep -q cboxSmokeUnlisted "$store" 2> /dev/null
expect "persist.global keeps nothing unlisted" "$?" 1
box "$dir" -- sh -c '
  f=$HOME/.claude/settings.json
  jaq -r ".'"$key"' // \"missing\"" "$f" > /work/persist.out
  stat -c %a "$f" > /work/persist-mode.out
'
expect "a later box starts with the kept key" "$(found persist.out)" carried
expect "the settings file it was handed is the agent's alone" "$(found persist-mode.out)" 600

echo
if [ "$failed" -eq 0 ]; then
  echo "smoke: all passed"
else
  echo "smoke: some failed; cbox's output is in $log"
fi
echo "smoke: files kept in $scratch"
exit $failed
