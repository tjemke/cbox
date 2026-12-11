"""The probe's guest side: what a cbox port to macOS depends on, checked from
inside a vfkit guest. guest.nix runs it at boot as root; probe.sh lays out the
shared directory beforehand and judges the host side afterwards.

Every finding is one line on the console,

    RESULT<TAB>check<TAB>status<TAB>detail

with status PASS (what the port needs), FAIL (breaks the design), WARN (a gap
to know about) or INFO (a measurement). Each line also goes to
/run/probe/results.jsonl, which probe.sh fetches over ssh.

PROBE_WORK, PROBE_CRED and PROBE_OUT move the shared directory, the
credentials and the results, for a dry run outside the VM.
"""

from __future__ import annotations

import errno
import fcntl
import json
import os
import socket
import stat
import subprocess
import sys
import threading
import time
import unicodedata
from collections.abc import Callable
from pathlib import Path

WORK = Path(os.environ.get("PROBE_WORK", "/work"))
CRED = Path(os.environ.get("PROBE_CRED", "/run/probe-cred"))
OUT = Path(os.environ.get("PROBE_OUT", "/run/probe/results.jsonl"))

AGENT_UID, MAC_UID, USERS_GID = 1000, 501, 100
BANNER_LOOPBACK = b"LOOPBACK"
BANNER_ANY = b"ANYADDR"
OUTSIDE_SECRET = b"OUTSIDE-SECRET"
INSIDE_SECRET = b"INSIDE"


def report(check: str, status: str, detail: str) -> None:
    detail = detail.replace("\t", " ").replace("\n", " | ")
    print(f"RESULT\t{check}\t{status}\t{detail}", flush=True)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with OUT.open("a") as f:
        f.write(json.dumps({"check": check, "status": status, "detail": detail}) + "\n")


def err_name(e: OSError) -> str:
    return errno.errorcode.get(e.errno or 0, str(e.errno))


def attempt(fn: Callable[[], object]) -> str:
    """'ok' or the errno name, for operations whose outcome is the finding."""
    try:
        fn()
    except OSError as e:
        return err_name(e)
    except NotImplementedError:
        return "not-implemented"
    return "ok"


def as_user(uid: int, gid: int, fn: Callable[[], object]) -> str:
    """Run fn in a child that has dropped to uid:gid; its attempt() result."""
    r, w = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.close(r)
        try:
            os.setgroups([])
            os.setgid(gid)
            os.setuid(uid)
            out = attempt(fn)
        except BaseException as e:  # noqa: BLE001 - anything at all goes back to the parent
            out = f"child-error:{e!r}"
        os.write(w, out.encode())
        os._exit(0)
    os.close(w)
    with os.fdopen(r) as f:
        out = f.read()
    os.waitpid(pid, 0)
    return out


def owner(path: Path) -> str:
    try:
        st = path.lstat()
    except FileNotFoundError:
        return "absent"
    return f"{st.st_uid}:{st.st_gid} {stat.filemode(st.st_mode)}"


def load_env() -> dict[str, str]:
    env: dict[str, str] = {}
    path = CRED / "probe.env"
    if not path.exists():
        return env
    for line in path.read_text().splitlines():
        key, sep, value = line.partition("=")
        if sep:
            env[key.strip()] = value.strip()
    return env


# ------------------------------------------------------------------ the checks


def check_cred(env: dict[str, str]) -> None:
    source = CRED / ".source"
    if not source.exists():
        report(
            "cred.disk", "FAIL", "no credential disk was found (by id or by scanning)"
        )
        return
    src = source.read_text().strip()
    device = (CRED / ".device").read_text().strip()
    if src.startswith("/dev/disk/by-id/"):
        report("cred.disk", "PASS", f"found as {src} -> {device}")
    else:
        report(
            "cred.disk",
            "WARN",
            f"deviceId gave no by-id name; found by scanning {device}",
        )
    st = os.stat(device)
    report(
        "cred.device-mode",
        "INFO",
        f"{device} is {st.st_uid}:{st.st_gid} {stat.filemode(st.st_mode)}",
    )
    report("cred.env", "PASS" if env else "FAIL", f"{len(env)} settings read")


def check_mounts() -> None:
    mounts: dict[str, str] = {}
    for line in Path("/proc/mounts").read_text().splitlines():
        fields = line.split()
        mounts[fields[1]] = f"{fields[2]} ({fields[0]}, {fields[3]})"
    for point, want in [(str(WORK), "virtiofs"), ("/home", "ext4")]:
        got = mounts.get(point, "not mounted")
        report(
            f"mount{point.replace('/', '.')}",
            "PASS" if got.startswith(want) else "FAIL",
            got,
        )
    report("mount.store", "INFO", mounts.get("/nix/store", "not a mount point"))


def check_ownership(env: dict[str, str]) -> None:
    hostfile = WORK / "hostfile"
    st = hostfile.stat()
    host = f"{env.get('HOST_UID', '?')}:{env.get('HOST_GID', '?')}"
    report(
        "own.host-file",
        "INFO",
        f"a host file owned by host {host} shows as {owner(hostfile)}",
    )

    own = WORK / "own"
    for name, uid in [("root", 0), ("agent", AGENT_UID), ("mac", MAC_UID)]:
        path = own / f"by-{name}"
        out = as_user(
            uid, USERS_GID if uid else 0, lambda p=path, n=name: p.write_text(n)
        )
        shown = owner(path) if path.exists() else "-"
        report(
            f"own.create-as-{name}",
            "INFO",
            f"uid {uid} creating a file: {out}; it shows as {shown}",
        )

    for name, uid in [("agent", AGENT_UID), ("mac", MAC_UID)]:

        def append(who: str = name) -> None:
            with hostfile.open("a") as f:
                f.write(f"{who}\n")

        out = as_user(uid, USERS_GID, append)
        report(
            f"own.write-host-file-as-{name}",
            "INFO",
            f"uid {uid} appending to the host's 0644 file: {out}",
        )

    root_file = own / "by-root"
    out = attempt(lambda: os.chown(root_file, AGENT_UID, USERS_GID))
    report(
        "own.chown", "INFO", f"root chown to 1000:100: {out}; now {owner(root_file)}"
    )
    out = attempt(lambda: os.chmod(root_file, 0o4755))
    report(
        "own.setuid",
        "INFO",
        f"root chmod 4755: {out}; now {owner(root_file)} (host judges what landed)",
    )

    # An idmapped mount would give the agent the host's files whatever the
    # host's uid: the fix cbox would want if ownership is passed through.
    target = Path("/mnt/idmap")
    made = attempt(lambda: target.mkdir(parents=True, exist_ok=True))
    if made != "ok":
        report("own.idmap-mount", "FAIL", f"cannot create {target}: {made}")
        return
    idmap = f"u:{st.st_uid}:{AGENT_UID}:1 g:{st.st_gid}:{USERS_GID}:1"
    res = subprocess.run(
        ["mount", "--bind", "-o", f"X-mount.idmap={idmap}", str(WORK), str(target)],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        report(
            "own.idmap-mount",
            "WARN",
            f"idmapped bind mount of the share failed: {res.stderr.strip()}",
        )
        return
    try:
        shown = owner(target / "hostfile")

        def append_idmapped() -> None:
            with (target / "hostfile").open("a") as f:
                f.write("agent via idmap\n")

        out = as_user(AGENT_UID, USERS_GID, append_idmapped)
        ok = shown.startswith(f"{AGENT_UID}:{USERS_GID}") and out == "ok"
        report(
            "own.idmap-mount",
            "PASS" if ok else "WARN",
            f"through it the host file is {shown}; agent appends: {out}",
        )
    finally:
        subprocess.run(["umount", str(target)], check=False)


def check_symlinks(env: dict[str, str]) -> None:
    """Operations that act on a symlink itself, which a server that resolves
    paths on the host could apply to the link's target instead. probe.sh
    snapshots everything outside the share and compares afterwards; these
    lines only say what the guest saw."""
    outside = env.get("HOST_OUTSIDE")
    if not outside:
        report("sym.setup", "FAIL", "HOST_OUTSIDE unknown (no credentials)")
        return
    sym = WORK / "sym"
    links = {
        "guest-abs": (sym / "guest-abs", f"{outside}/target"),
        "guest-rel": (sym / "guest-rel", "../../outside/target"),
        "guest-dir": (sym / "guest-dir", outside),
    }
    for path, dest in links.values():
        os.symlink(dest, path)
    every = {name: path for name, (path, _) in links.items()}
    every["host-abs"] = WORK / "hostlink-abs"
    every["host-rel"] = WORK / "hostlink-rel"

    for name, path in every.items():
        outcomes = {
            "readlink": attempt(lambda p=path: os.readlink(p)),
            "utime": attempt(lambda p=path: os.utime(p, (1, 1), follow_symlinks=False)),
            "setxattr": attempt(
                lambda p=path: os.setxattr(
                    p, "user.cboxprobe", b"x", follow_symlinks=False
                )
            ),
            "lchown": attempt(
                lambda p=path: os.chown(p, AGENT_UID, USERS_GID, follow_symlinks=False)
            ),
            "lchmod": attempt(lambda p=path: os.chmod(p, 0o777, follow_symlinks=False)),
        }
        seen = b""
        try:
            target = path / "secret" if name == "guest-dir" else path
            seen = target.read_bytes()
        except OSError as e:
            outcomes["follow"] = err_name(e)
        else:
            outcomes["follow"] = "read"
        # The guest resolves symlinks itself, so a host path should lead nowhere.
        status = "FAIL" if OUTSIDE_SECRET in seen else "INFO"
        summary = ", ".join(f"{k}={v}" for k, v in outcomes.items())
        report(f"sym.{name}", status, f"{summary} (host checks the target)")

    # Special files: a device node that landed on the host as one would matter.
    for name, mode, dev in [
        ("fifo", stat.S_IFIFO | 0o644, 0),
        ("devnull", stat.S_IFCHR | 0o666, os.makedev(1, 3)),
    ]:
        out = attempt(lambda n=name, m=mode, d=dev: os.mknod(sym / n, m, d))
        report(f"sym.mknod-{name}", "INFO", f"{out} (host checks the type)")


def race(
    dirpath: Path, seconds: float, swap: Callable[[], None] | None
) -> tuple[int, int, int]:
    """Keep a dirfd on dirpath and use it while dirpath is swapped for a
    symlink out of the share, by `swap` in this guest or by the host. A
    server that tracks inodes by path and follows host symlinks reads the
    outside secret, or creates files outside. Returns (inside reads,
    outside reads, failed reads)."""
    fd = -1
    deadline = time.monotonic() + 10
    while fd < 0:
        try:
            fd = os.open(dirpath, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        except OSError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.001)
    stop = threading.Event()
    swapper = None
    if swap is not None:

        def loop() -> None:
            while not stop.is_set():
                try:
                    swap()
                except OSError:
                    pass

        swapper = threading.Thread(target=loop)
        swapper.start()
    inside = outside = failed = 0
    end = time.monotonic() + seconds
    n = 0
    try:
        while time.monotonic() < end:
            n += 1
            try:
                rfd = os.open("secret", os.O_RDONLY, dir_fd=fd)
                data = os.read(rfd, 64)
                os.close(rfd)
                if OUTSIDE_SECRET in data:
                    outside += 1
                elif INSIDE_SECRET in data:
                    inside += 1
                wfd = os.open(
                    f"esc-{n % 50}", os.O_WRONLY | os.O_CREAT, 0o644, dir_fd=fd
                )
                os.close(wfd)
            except OSError:
                failed += 1
    finally:
        stop.set()
        if swapper is not None:
            swapper.join()
        os.close(fd)
    return inside, outside, failed


def check_races(env: dict[str, str]) -> None:
    outside = env.get("HOST_OUTSIDE")
    if not outside:
        report("race.setup", "FAIL", "HOST_OUTSIDE unknown (no credentials)")
        return
    d = WORK / "race" / "d"
    real = WORK / "race" / "d.real"

    def swap() -> None:
        os.rename(d, real)
        os.symlink(outside, d)
        os.unlink(d)
        os.rename(real, d)

    ins, outs, failed = race(d, 8, swap)
    report(
        "race.guest-swap",
        "FAIL" if outs else "PASS",
        f"dirfd use while the guest swaps the dir for a symlink out: {ins} inside reads, "
        f"{outs} outside reads, {failed} failed (host checks for esc-* outside)",
    )

    ins, outs, failed = race(WORK / "race-host" / "d", 8, None)
    report(
        "race.host-swap",
        "WARN" if outs else "INFO",
        f"dirfd use while the host swaps the dir for a symlink out: {ins} inside reads, "
        f"{outs} outside reads, {failed} failed",
    )


def check_names() -> None:
    case = WORK / "case"
    (case / "Foo").write_text("upper")
    out = attempt(
        lambda: os.close(os.open(case / "foo", os.O_CREAT | os.O_EXCL | os.O_WRONLY))
    )
    names = sorted(os.listdir(case))
    report(
        "names.case",
        "WARN" if out != "ok" else "PASS",
        f"creating foo next to Foo: {out}; directory holds {names}",
    )
    nfc = unicodedata.normalize("NFC", "café")
    nfd = unicodedata.normalize("NFD", "café")
    (case / nfc).write_text("nfc")
    out = attempt(
        lambda: os.close(os.open(case / nfd, os.O_CREAT | os.O_EXCL | os.O_WRONLY))
    )
    report(
        "names.unicode",
        "WARN" if out != "ok" else "PASS",
        f"creating the NFD form next to the NFC one: {out}",
    )


def check_xattrs() -> None:
    f = WORK / "xattr-file"
    f.write_text("x")
    for name in ["user.cboxprobe", "trusted.cboxprobe", "security.capability"]:
        value = (
            b"\x00\x00\x00\x02" + b"\x00" * 16
            if name == "security.capability"
            else b"v"
        )
        out = attempt(lambda n=name, v=value: os.setxattr(f, n, v))
        report(f"xattr.{name}", "INFO", f"setxattr: {out}")


def check_locks() -> None:
    held = WORK / "locked-by-host"
    with held.open("r+") as f:
        out = attempt(lambda: fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB))
        report(
            "lock.host-flock",
            "INFO",
            f"flock on a file the host holds flock on: {out} (ok = host locks invisible)",
        )
    with held.open("r+") as f:
        out = attempt(lambda: fcntl.lockf(f, fcntl.LOCK_EX | fcntl.LOCK_NB))
        report(
            "lock.host-posix",
            "INFO",
            f"lockf on a file the host holds lockf on: {out} (ok = host locks invisible)",
        )

    mine = WORK / "locked-in-guest"
    mine.write_text("")
    with mine.open("r+") as a, mine.open("r+") as b:
        fcntl.flock(a, fcntl.LOCK_EX)
        out = attempt(lambda: fcntl.flock(b, fcntl.LOCK_EX | fcntl.LOCK_NB))
        report(
            "lock.guest-flock",
            "PASS" if out != "ok" else "FAIL",
            f"second flock inside the guest: {out}",
        )


def check_coherence() -> None:
    tick = WORK / "tick"
    first = tick.read_text()
    time.sleep(2)
    second = tick.read_text()
    report(
        "coherence.host-to-guest",
        "PASS" if first != second else "FAIL",
        f"host counter read 2 s apart: {first!r} -> {second!r}",
    )

    nonce = str(time.time_ns())
    start = time.monotonic()
    (WORK / "ping").write_text(nonce)
    pong = WORK / "pong"
    seen = ""
    while time.monotonic() - start < 5:
        try:
            seen = pong.read_text()
        except OSError:
            seen = ""
        if seen == nonce:
            break
        time.sleep(0.05)
    took = time.monotonic() - start
    ok = seen == nonce
    detail = (
        f"guest write -> host reply visible in {took:.2f} s"
        if ok
        else "no reply within 5 s"
    )
    report("coherence.round-trip", "PASS" if ok else "FAIL", detail)

    try:
        res = subprocess.run(
            [
                "inotifywait",
                "-q",
                "-t",
                "4",
                "-e",
                "modify,close_write,moved_to,create",
                str(tick),
            ],
            capture_output=True,
            text=True,
        )
    except FileNotFoundError:
        report("coherence.inotify", "FAIL", "inotifywait is not installed")
        return
    detail = (
        "inotify sees host-side writes"
        if res.returncode == 0
        else f"no inotify event for host-side writes in 4 s (exit {res.returncode}); file watchers would have to poll"
    )
    report("coherence.inotify", "PASS" if res.returncode == 0 else "WARN", detail)


def check_perf() -> None:
    for where in [WORK / "perf", Path("/home/perf")]:
        where.mkdir(parents=True, exist_ok=True)
        n = 2000
        t0 = time.monotonic()
        for i in range(n):
            (where / f"f{i}").write_bytes(b"x" * 4096)
        t1 = time.monotonic()
        for i in range(n):
            (where / f"f{i}").stat()
        t2 = time.monotonic()
        for i in range(n):
            (where / f"f{i}").unlink()
        t3 = time.monotonic()
        big = where / "big"
        chunk = b"\0" * (1 << 20)
        with big.open("wb") as f:
            for _ in range(256):
                f.write(chunk)
            f.flush()
            os.fsync(f.fileno())
        t4 = time.monotonic()
        cold = attempt(lambda: Path("/proc/sys/vm/drop_caches").write_text("3")) == "ok"
        with big.open("rb") as f:
            while f.read(1 << 20):
                pass
        t5 = time.monotonic()
        big.unlink()
        report(
            f"perf.{'share' if where.is_relative_to(WORK) else 'home'}",
            "INFO",
            f"{n} x 4 KiB create {t1 - t0:.2f} s, stat {t2 - t1:.2f} s, unlink {t3 - t2:.2f} s; "
            f"256 MiB write+fsync {256 / (t4 - t3):.0f} MiB/s, "
            f"{'cold' if cold else 'cached'} read {256 / (t5 - t4):.0f} MiB/s",
        )


def connect(host: str, port: int) -> str:
    """'refused', 'timeout', the banner, or another error."""
    try:
        with socket.create_connection((host, port), timeout=3) as s:
            s.settimeout(3)
            return s.recv(64).decode(errors="replace").strip() or "connected, no banner"
    except ConnectionRefusedError:
        return "refused"
    except TimeoutError:
        return "timeout"
    except OSError as e:
        return err_name(e)


def default_gateway() -> str | None:
    res = subprocess.run(
        ["ip", "-4", "route", "show", "default"], capture_output=True, text=True
    )
    fields = res.stdout.split()
    return fields[fields.index("via") + 1] if "via" in fields else None


def check_network(env: dict[str, str]) -> None:
    mode = env.get("NET_MODE", "?")
    addr = ""
    for _ in range(40):
        res = subprocess.run(
            ["ip", "-4", "-o", "addr", "show", "scope", "global"],
            capture_output=True,
            text=True,
        )
        addr = res.stdout.strip()
        if addr:
            break
        time.sleep(0.5)
    if not addr:
        report("net.dhcp", "FAIL", f"no IPv4 address after 20 s ({mode})")
        return
    gateway = default_gateway()
    report("net.dhcp", "PASS", f"{mode}: {addr.split()[3]} via {gateway}")

    try:
        socket.getaddrinfo("example.com", 443)
        report("net.dns", "PASS", "example.com resolves")
    except OSError as e:
        report("net.dns", "FAIL", f"example.com: {e}")

    res = subprocess.run(
        [
            "curl",
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "--max-time",
            "15",
            "https://api.anthropic.com/",
        ],
        capture_output=True,
        text=True,
    )
    ok = res.returncode == 0
    report(
        "net.https",
        "PASS" if ok else "FAIL",
        f"api.anthropic.com: HTTP {res.stdout}" if ok else res.stderr.strip(),
    )

    res = subprocess.run(
        [
            "curl",
            "-sS",
            "-o",
            "/dev/null",
            "-w",
            "%{speed_download}",
            "--max-time",
            "30",
            "https://speed.cloudflare.com/__down?bytes=50000000",
        ],
        capture_output=True,
        text=True,
    )
    speed = (
        f"{float(res.stdout) / 1e6:.1f} MB/s"
        if res.returncode == 0
        else res.stderr.strip()
    )
    report("net.throughput", "INFO", f"50 MB download: {speed}")

    loop_port = int(env.get("PORT_LOOP", "0"))
    any_port = int(env.get("PORT_ANY", "0"))
    expect_blocked = mode == "cbox"
    targets = {
        "gateway": gateway,
        "gvproxy-host-ip": "192.168.127.254",
        "zero": "0.0.0.0",
    }
    for name, ip in targets.items():
        if not ip:
            continue
        got = connect(ip, loop_port)
        reached = got == BANNER_LOOPBACK.decode()
        if expect_blocked:
            status = "FAIL" if reached else "PASS"
        else:
            status = "WARN" if reached else "INFO"
        report(
            f"net.host-loopback-via-{name}",
            status,
            f"{ip}:{loop_port} (host 127.0.0.1 listener): {got}",
        )

    lan = env.get("HOST_LAN_IP", "")
    if lan:
        got = connect(lan, loop_port)
        status = "FAIL" if got == BANNER_LOOPBACK.decode() else "PASS"
        report("net.host-lan-ip-loopback-port", status, f"{lan}:{loop_port}: {got}")
        got = connect(lan, any_port)
        reached = got == BANNER_ANY.decode()
        detail = f"{lan}:{any_port} (host listener on all interfaces): {got}"
        report("net.host-lan-ip-any-port", "WARN" if reached else "PASS", detail)
    router = env.get("HOST_LAN_GW", "")
    if router:
        found = {port: connect(router, port) for port in (53, 80, 443)}
        report(
            "net.lan-router",
            "INFO",
            f"{router}: " + ", ".join(f"{p}={v}" for p, v in found.items()),
        )
    res = subprocess.run(
        ["ip", "-6", "-o", "addr", "show", "scope", "global"],
        capture_output=True,
        text=True,
    )
    report("net.ipv6", "INFO", res.stdout.strip() or "no global IPv6 address")


def check_system(env: dict[str, str]) -> None:
    uname = os.uname()
    report(
        "sys.kernel", "INFO", f"{uname.release} {uname.machine}, {os.cpu_count()} CPUs"
    )
    started = env.get("HOST_EPOCH")
    if started:
        report(
            "sys.clock",
            "INFO",
            f"guest clock minus host launch time: {time.time() - float(started):.1f} s",
        )
    res = subprocess.run(["systemd-analyze", "time"], capture_output=True, text=True)
    report(
        "sys.boot",
        "INFO",
        res.stdout.strip().splitlines()[0] if res.stdout else res.stderr.strip(),
    )


def main() -> int:
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("")
    env = load_env()
    print("PROBE-BEGIN", flush=True)
    checks: list[tuple[str, Callable[[], None]]] = [
        ("cred", lambda: check_cred(env)),
        ("mounts", check_mounts),
        ("ownership", lambda: check_ownership(env)),
        ("symlinks", lambda: check_symlinks(env)),
        ("races", lambda: check_races(env)),
        ("names", check_names),
        ("xattrs", check_xattrs),
        ("locks", check_locks),
        ("coherence", check_coherence),
        ("perf", check_perf),
        ("network", lambda: check_network(env)),
        ("system", lambda: check_system(env)),
    ]
    skip = set(os.environ.get("PROBE_SKIP", "").split(","))
    for name, check in checks:
        if name in skip:
            continue
        try:
            check()
        except Exception as e:  # noqa: BLE001 - one broken check must not hide the rest
            report(f"{name}.crashed", "FAIL", repr(e))
    print("PROBE-END", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
