#!/usr/bin/env python3
"""Run out of memory the way a big build does: many processes, none huge.

Forks 64 MiB workers until together they ask for 1.5 times the box's RAM, has
each fill its memory in steps, holds it for a while, and reports how many were
killed. Every worker is smaller than the claude process that started it, so
when they all share a cgroup with the harness, as before cbox.memoryGuard, the
kernel's first victim is claude. In Claude Code's tool cgroup the victims are
workers, and claude lives to answer.

The report goes to hog.out in the current directory (the project, /work), so
the host can read it whatever the agent says or doesn't say.
"""

import os
import signal
import sys
import time

CHUNK = 64 << 20
STEP = 8 << 20
PAGE = 4096
HOLD_S = 20


def mem_total():
    with open("/proc/meminfo") as f:
        for line in f:
            if line.startswith("MemTotal:"):
                return int(line.split()[1]) * 1024
    raise SystemExit("hog: no MemTotal in /proc/meminfo")


def worker():
    held = []
    for _ in range(CHUNK // STEP):
        b = bytearray(STEP)
        b[::PAGE] = b"\x01" * (STEP // PAGE)  # touch every page: really resident
        held.append(b)
        time.sleep(0.05)
    time.sleep(HOLD_S)


def main():
    total = mem_total()
    n = (total * 3 // 2) // CHUNK + 1
    with open("/proc/self/cgroup") as f:
        cgroup = f.read().strip()
    limit = os.environ.get("CLAUDE_CODE_TOOL_MEMORY_LIMIT", "(unset)")
    report = open("hog.out", "w", buffering=1)
    report.write(f"cgroup: {cgroup}\n")
    report.write(f"CLAUDE_CODE_TOOL_MEMORY_LIMIT: {limit}\n")
    report.write(f"box: {total >> 20} MiB; asking for {n} x {CHUNK >> 20} MiB = {n * CHUNK >> 20} MiB\n")

    pids = []
    for _ in range(n):
        pid = os.fork()
        if pid == 0:
            try:
                worker()
            finally:
                os._exit(0)
        pids.append(pid)

    killed = 0
    for pid in pids:
        _, status = os.waitpid(pid, 0)
        if os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGKILL:
            killed += 1
    line = f"killed: {killed} of {n} workers"
    report.write(line + "\n")
    print(line)
    sys.exit(1 if killed else 0)


if __name__ == "__main__":
    main()
