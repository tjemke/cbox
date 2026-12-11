# Probe: what a macOS port stands on

cbox is Linux-only. `darwin-port.md` at the repo root explains how a port to
nix-darwin would work: microvm.nix's vfkit runner instead of QEMU, Apple's
built-in virtiofs instead of virtiofsd, gvproxy instead of passt, vfkit's
vsock socket instead of vhost-vsock, and a credential disk instead of fw_cfg.
Several of the facts that design rests on can only be checked on a Mac. This
probe checks them, so the port starts from measurements rather than guesses.

`probe.sh` boots one small NixOS guest (`guest.nix`) through the same
microvm.nix vfkit runner and wiring cbox would use. The guest runs
`guest_probe.py` at boot, and `host_helper.py` plays the host's part and
judges what landed on the host afterwards. It is not cbox's image, and it
neither builds nor runs cbox.

## Run it

You need an Apple Silicon Mac with Nix and a Linux builder: the guest is
`aarch64-linux`, so the build fails without one. nix-darwin's
`nix.linux-builder.enable = true;` is enough. Then, from a checkout:

```sh
test/darwin-probe/probe.sh                       # gvproxy, with cbox's NAT table
test/darwin-probe/probe.sh --net gvproxy-default # gvproxy as it ships, for comparison
test/darwin-probe/probe.sh --net vznat           # vfkit's own NAT, for comparison
```

The first run builds the guest, which takes a while. After that, each run
takes a few minutes, most of it the race and performance checks. Pass
`--keep` to keep the scratch directory (`/tmp/cbp.*`, with `console.log`,
`gvproxy.log` and the shared directory).

Every run writes `results-<net>.tsv` next to the script; git ignores these
files. They contain your Mac's LAN address and its default gateway, so read
them before you paste them anywhere.

## What it checks

Each line of output is `status check detail`:

- **PASS**: what the port needs.
- **FAIL**: something that breaks the design.
- **WARN**: a gap the port has to live with or work around.
- **INFO**: a measurement.

The exit status is 1 if any check FAILed.

| Area | Checks | What the answer decides |
|---|---|---|
| Credentials | `cred.*` | Whether a read-only raw disk with `deviceId=cboxcred` shows up as `/dev/disk/by-id/virtio-cboxcred`. This is the fw_cfg replacement. |
| Mounts | `mount.*`, `host.sparse-volume` | Whether virtiofs mounts, and whether the runner's host-side `mkfs.ext4` volume works and stays sparse on APFS. |
| Ownership | `own.*`, `host.own-*`, `host.setuid` | What uid the guest sees on host files, what guest uids turn into on the host, whether uid 1000 or 501 can write, and whether an idmapped bind mount works. This decides how the agent's uid is handled. |
| Symlinks | `sym.*`, `host.outside-unchanged` | Whether `lutimes`, `lsetxattr`, `lchown` or `lchmod` on a symlink touch the link's target outside the share. Host-made and guest-made links are both tested, absolute and relative. Device nodes and fifos are included. |
| Races | `race.guest-swap`, `host.race-escapes` | **The security check.** A guest process keeps a directory fd while the guest swaps that directory for a symlink to outside the share. A server that tracks inodes by path would follow the link. |
| Races | `race.host-swap` | The same with the host doing the swapping. Informational, since the guest can't rename on the host directly. |
| Names | `names.*` | Case-insensitivity (`Foo` and `foo`) and Unicode normalisation on APFS. Both matter for git checkouts. |
| xattrs, locks | `xattr.*`, `lock.*` | Which xattr namespaces pass through, and whether host locks are visible in the guest. With virtiofsd they aren't, and cbox already warns about that. |
| Coherence | `coherence.*` | Whether host writes show up in the guest, the round-trip latency, and whether inotify sees host changes (file watchers need it). |
| Performance | `perf.*` | Small-file and sequential throughput on the share and on an ext4 volume. vibe measured 9p as unusably slow; this checks virtiofs. |
| Network | `net.*`, `host.no-ssh-forward` | DHCP, DNS, HTTPS and throughput. Also whether the host's `127.0.0.1` services are reachable through the gateway, gvproxy's host IP or `0.0.0.0`, which in `cbox` mode must be refused. Whether the Mac's LAN address reaches its services bound to all interfaces, which is expected and is the gap the guest-side nftables rule covers. And whether gvproxy opened its default `127.0.0.1:2222` ssh forward. |
| Transport | `host.ssh-over-vsock`, `host.ssh-fetch`, `host.shutdown` | ssh with a pinned host key through vfkit's vsock unix socket, and a clean stop over vfkit's REST API. |
| System | `sys.*` | Kernel, boot time, and clock offset. |

The symlink and race checks have a known-positive control. Run on Linux
directly against a host directory, with no VM in between,
`guest_probe.py` reports `sym.*` FAIL, because the links really do get
followed. So the checks can see the failure they look for.

## Dry run without a Mac

The Python halves run anywhere, which is how they were tested:

```sh
s=$(mktemp -d); mkdir "$s/cred"
python3 -I test/darwin-probe/host_helper.py layout "$s"
python3 -I test/darwin-probe/host_helper.py serve "$s" &
sleep 1; read -r lp ap <"$s/ports"
printf 'HOST_OUTSIDE=%s\nPORT_LOOP=%s\nPORT_ANY=%s\nNET_MODE=cbox\n' "$s/outside" "$lp" "$ap" >"$s/cred/probe.env"
PROBE_WORK=$s/share PROBE_CRED=$s/cred PROBE_OUT=$s/out.jsonl PROBE_SKIP=mounts,network \
  python3 -I test/darwin-probe/guest_probe.py
kill %1
```

Without root, the ownership and perf checks report permission errors, and
without a VM the symlink checks fail as described above.
