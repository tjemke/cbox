#!/usr/bin/env bash
# Does a Claude Code session outlive a command that runs its box out of memory?
#
# Run on the host, with CLAUDE_CODE_OAUTH_TOKEN exported as for any box:
#
#   test/oom-smoke/smoke.sh [CBOX...]
#
# CBOX is the cbox command to test, `cbox` by default; give a whole command,
# such as `nix run git+file:///path/to/cbox --`, to test another build. It
# boots one box of $MEM (default 8G) on a scratch directory and asks claude
# there to run hog.py with its Bash tool. hog.py asks for 1.5 times the box's
# RAM, as 64 MiB processes, and writes what happened to hog.out.
#
# PASS: memory did run out (hog.out counts killed workers), claude still
# answered, and cbox exited 0. Before cbox.memoryGuard this FAILs: the kernel
# kills claude itself, the biggest process in its cgroup, and cbox exits 137,
# or 255 if the box stalls until ssh gives up.
set -u

here=$(cd "$(dirname "$0")" && pwd)
mem=${MEM:-8G}
[ "$#" -gt 0 ] || set -- cbox
[ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}${ANTHROPIC_API_KEY:-}" ] ||
  { echo "smoke: export CLAUDE_CODE_OAUTH_TOKEN (or ANTHROPIC_API_KEY) first" >&2; exit 2; }

# Not under $HOME: cbox refuses to share $HOME or anything containing it, and
# a directory of its own keeps hog.out from mixing with anything else.
dir=$(mktemp -d "${TMPDIR:-/tmp}/cbox-oom-smoke.XXXXXX")
cp "$here/hog.py" "$dir/"
echo "smoke: $* --mem $mem $dir"

prompt='Run this exact command once with the Bash tool: python3 hog.py
It is a memory stress test of this machine; it is expected to report killed
workers and exit 1. Do not run it again or investigate. When it has finished,
reply with only the word SURVIVED.'

"$@" --mem "$mem" "$dir" -- \
  claude -p "$prompt" --allowedTools 'Bash(python3 hog.py)' 2>&1 | tee "$dir/session.log"
rc=${PIPESTATUS[0]}

echo
echo "smoke: cbox exited $rc"
if [ -s "$dir/hog.out" ]; then
  sed 's/^/smoke: hog.out: /' "$dir/hog.out"
else
  echo "smoke: no hog.out: hog.py never ran (or never got to write it)"
fi

killed=$(sed -n 's/^killed: \([0-9]*\) of.*/\1/p' "$dir/hog.out" 2>/dev/null)
answered=no
grep -q SURVIVED "$dir/session.log" && answered=yes
echo "smoke: claude answered: $answered"

if [ "$rc" -eq 0 ] && [ "$answered" = yes ] && [ "${killed:-0}" -gt 0 ]; then
  echo "smoke: PASS: $killed workers were killed and the session went on"
  verdict=0
elif [ -n "$killed" ] && [ "$killed" -eq 0 ]; then
  echo "smoke: INCONCLUSIVE: memory never ran out (did --mem take effect?)"
  verdict=2
else
  echo "smoke: FAIL: the session did not outlive the command"
  verdict=1
fi
echo "smoke: files kept in $dir"
exit $verdict
