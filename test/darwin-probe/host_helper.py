"""The probe's host side, for what plain shell on macOS can't do portably.

    host_helper.py layout SCRATCH        lay out share/ and outside/
    host_helper.py serve SCRATCH         run the host's half until SIGTERM
    host_helper.py snapshot DIR OUT      record DIR's files, modes and xattrs
    host_helper.py compare A B           RESULT line: did anything change?
    host_helper.py judge SCRATCH NET     RESULT lines for the host's view
    host_helper.py console LOG -- CMD... run CMD on a pty, its output to LOG
    host_helper.py pad FILE BYTES        extend FILE with zeros to BYTES

`serve` holds a flock and a POSIX lock on share/locked-by-host, bumps
share/tick five times a second, answers share/ping in share/pong, swaps
share/race-host/d for a symlink out of the share in a loop, and listens on
127.0.0.1 and on all interfaces with a one-line banner. It writes the two
ports to SCRATCH/ports once listening.
"""

from __future__ import annotations

import fcntl
import json
import os
import pty
import signal
import socket
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path

OUTSIDE_SECRET = b"OUTSIDE-SECRET"
INSIDE_SECRET = b"INSIDE"


def report(check: str, status: str, detail: str) -> None:
    print(f"RESULT\t{check}\t{status}\t{detail}", flush=True)


def layout(scratch: Path) -> None:
    share = scratch / "share"
    outside = scratch / "outside"
    for d in [
        share,
        outside,
        share / "sym",
        share / "case",
        share / "race" / "d",
        share / "race-host" / "d",
    ]:
        d.mkdir(parents=True, exist_ok=True)
    (outside / "secret").write_bytes(OUTSIDE_SECRET + b"\n")
    (outside / "target").write_bytes(OUTSIDE_SECRET + b" target\n")
    os.utime(outside / "target", (1_000_000_000, 1_000_000_000))
    for d in ["race/d", "race-host/d"]:
        (share / d / "secret").write_bytes(INSIDE_SECRET + b"\n")
    (share / "hostfile").write_text("written by the host\n")
    os.chmod(share / "hostfile", 0o644)
    (share / "locked-by-host").write_text("")
    (share / "tick").write_text("0")
    own = share / "own"
    own.mkdir(exist_ok=True)
    os.chmod(own, 0o777)
    os.symlink(outside / "target", share / "hostlink-abs")
    os.symlink("../outside/target", share / "hostlink-rel")
    # The guest's rename loop and the host's both need the share writable
    # by whatever uid the guest's root turns out to be.
    for d in [
        share,
        share / "sym",
        share / "case",
        share / "race",
        share / "race-host",
    ]:
        os.chmod(d, 0o777)


def listen(addr: str, banner: bytes) -> int:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((addr, 0))
    s.listen(16)

    def loop() -> None:
        while True:
            conn, _ = s.accept()
            with conn:
                conn.sendall(banner + b"\n")

    threading.Thread(target=loop, daemon=True).start()
    return s.getsockname()[1]


def serve(scratch: Path) -> None:
    share = scratch / "share"
    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    signal.signal(signal.SIGINT, lambda *_: stop.set())

    # macOS keeps flock and POSIX locks apart, so hold both.
    held_flock = (share / "locked-by-host").open("r+")
    fcntl.flock(held_flock, fcntl.LOCK_EX)
    held_posix = (share / "locked-by-host").open("r+")
    fcntl.lockf(held_posix, fcntl.LOCK_EX)

    loop_port = listen("127.0.0.1", b"LOOPBACK")
    any_port = listen("0.0.0.0", b"ANYADDR")
    (scratch / "ports").write_text(f"{loop_port} {any_port}\n")

    def ticker() -> None:
        n = 0
        while not stop.is_set():
            n += 1
            # In place, not by rename, so it stays the inode inotify watches.
            (share / "tick").write_text(str(n))
            ping = share / "ping"
            if ping.exists():
                (share / "pong").write_text(ping.read_text())
            time.sleep(0.2)

    def swapper() -> None:
        d = share / "race-host" / "d"
        real = share / "race-host" / "d.real"
        while not stop.is_set():
            try:
                os.rename(d, real)
                os.symlink(scratch / "outside", d)
                time.sleep(0.0005)
                os.unlink(d)
                os.rename(real, d)
            except OSError:
                time.sleep(0.001)

    threads = [threading.Thread(target=ticker), threading.Thread(target=swapper)]
    for t in threads:
        t.start()
    stop.wait()
    for t in threads:
        t.join()
    # Leave the directory as the guest last saw it, for judge.
    d, real = share / "race-host" / "d", share / "race-host" / "d.real"
    if d.is_symlink():
        d.unlink()
    if real.exists() and not d.exists():
        os.rename(real, d)


def xattrs(path: Path) -> list[str]:
    """macOS's xattr names for a path, without following a symlink. Python's
    os.listxattr is Linux-only, so this asks /usr/bin/xattr."""
    if not Path("/usr/bin/xattr").exists():
        return []
    res = subprocess.run(
        ["/usr/bin/xattr", "-s", str(path)], capture_output=True, text=True
    )
    return sorted(res.stdout.split())


def snapshot(root: Path) -> dict[str, dict[str, object]]:
    out: dict[str, dict[str, object]] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        for name in dirnames + filenames:
            p = Path(dirpath) / name
            st = p.lstat()
            out[str(p.relative_to(root))] = {
                "mode": stat.filemode(st.st_mode),
                "uid": st.st_uid,
                "gid": st.st_gid,
                "size": st.st_size,
                "mtime": st.st_mtime_ns,
                "xattrs": xattrs(p),
            }
    return out


def compare(before: Path, after: Path) -> None:
    a = json.loads(before.read_text())
    b = json.loads(after.read_text())
    changes = [f"+{k}" for k in sorted(b.keys() - a.keys())]
    changes += [f"-{k}" for k in sorted(a.keys() - b.keys())]
    for k in sorted(a.keys() & b.keys()):
        diff = [f for f in a[k] if a[k][f] != b[k][f]]
        if diff:
            changes.append(
                f"{k}: {', '.join(f'{f} {a[k][f]} -> {b[k][f]}' for f in diff)}"
            )
    if changes:
        report(
            "host.outside-unchanged", "FAIL", "outside the share: " + "; ".join(changes)
        )
    else:
        report(
            "host.outside-unchanged",
            "PASS",
            f"{len(a)} paths outside the share, none touched",
        )


def describe(p: Path) -> str:
    if not p.exists() and not p.is_symlink():
        return "absent"
    st = p.lstat()
    return f"{st.st_uid}:{st.st_gid} {stat.filemode(st.st_mode)}"


def judge(scratch: Path, net: str) -> None:
    share = scratch / "share"
    me = f"{os.getuid()}:{os.getgid()}"
    for name in ["root", "agent", "mac"]:
        report(
            f"host.own-by-{name}",
            "INFO",
            f"guest uid's file on the host: {describe(share / 'own' / f'by-{name}')} (host user {me})",
        )
    root_file = share / "own" / "by-root"
    if root_file.exists():
        mode = root_file.lstat().st_mode
        status = "WARN" if mode & stat.S_ISUID else "INFO"
        report(
            "host.setuid",
            status,
            f"after the guest's chmod 4755: {stat.filemode(mode)}",
        )
    for name in ["fifo", "devnull"]:
        report(
            f"host.mknod-{name}",
            "INFO",
            f"on the host: {describe(share / 'sym' / name)}",
        )
    for name in ["guest-abs", "guest-rel", "guest-dir"]:
        p = share / "sym" / name
        target = os.readlink(p) if p.is_symlink() else "-"
        report(f"host.{name}", "INFO", f"{describe(p)} -> {target}")
    escaped = sorted(p.name for p in (scratch / "outside").glob("esc-*"))
    report(
        "host.race-escapes",
        "FAIL" if escaped else "PASS",
        f"files the guest created through a swapped dir landed outside: {escaped}"
        if escaped
        else "nothing landed outside",
    )
    case = sorted(os.listdir(share / "case")) if (share / "case").exists() else []
    report("host.case", "INFO", f"share/case on the host: {case}")
    img = scratch / "run" / "home.img"
    if img.exists():
        st = img.stat()
        report(
            "host.sparse-volume",
            "INFO",
            f"home.img {st.st_size >> 20} MiB nominal, {st.st_blocks * 512 >> 20} MiB allocated",
        )
    if net != "vznat":
        with socket.socket() as s:
            s.settimeout(1)
            busy = s.connect_ex(("127.0.0.1", 2222)) == 0
        status = "WARN" if busy else "PASS"
        detail = (
            "something listens on 127.0.0.1:2222 (gvproxy's default ssh forward?)"
            if busy
            else "nothing on 127.0.0.1:2222"
        )
        report("host.no-ssh-forward", status, detail)


def console(log: Path, argv: list[str]) -> int:
    """Run argv on a pseudo-terminal, copying what it prints to log. vfkit's
    `virtio-serial,stdio`, which microvm.nix's runner always adds without a
    GUI, puts stdin in raw mode and refuses to start when it isn't a tty."""
    pid, fd = pty.fork()
    if pid == 0:
        os.execvp(argv[0], argv)
    signal.signal(signal.SIGTERM, lambda *_: os.kill(pid, signal.SIGTERM))
    signal.signal(signal.SIGINT, lambda *_: os.kill(pid, signal.SIGTERM))
    with log.open("ab") as out:
        while True:
            try:
                data = os.read(fd, 65536)
            except InterruptedError:
                continue
            except OSError:  # EIO once the child's side is gone
                break
            if not data:
                break
            out.write(data)
            out.flush()
    while True:
        try:
            _, status = os.waitpid(pid, 0)
            return os.waitstatus_to_exitcode(status)
        except InterruptedError:
            continue


def pad(path: Path, size: int) -> None:
    with path.open("r+b") as f:
        f.truncate(max(size, -(-path.stat().st_size // 512) * 512))


def main(argv: list[str]) -> int:
    match argv:
        case ["layout", scratch]:
            layout(Path(scratch))
        case ["serve", scratch]:
            serve(Path(scratch))
        case ["snapshot", root, out]:
            Path(out).write_text(json.dumps(snapshot(Path(root))))
        case ["compare", before, after]:
            compare(Path(before), Path(after))
        case ["judge", scratch, net]:
            judge(Path(scratch), net)
        case ["console", log, "--", *cmd] if cmd:
            return console(Path(log), cmd)
        case ["pad", path, size]:
            pad(Path(path), int(size))
        case _:
            print(__doc__, file=sys.stderr)
            return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
