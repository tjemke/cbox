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
# mkCbox and one persist.global key, so the persist-global checks have
# something to carry; the image is the same as without it. Settings kept
# for later boxes go to a scratch XDG_STATE_HOME, not yours.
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

# --- boot, exit status, the command's own arguments ---------------------------

weird="it's \$(id) \`id\` \\ a  b"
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
  box "$dir" -- sh -c 'if [ -e /run/cbox/shared ]; then echo shared; else echo alone; fi > /work/shared.out'
  expect "a second box on a directory is told it shares it" "$(found shared.out)" shared
else
  fail "a second box on a directory is told it shares it: the first box never came up"
fi
touch "$dir/a-stop"
wait "$first"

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
