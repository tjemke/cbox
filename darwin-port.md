# Porting cbox to nix-darwin: findings

Investigated in December 2026 from a Linux box, with no Mac to boot anything
on. Facts below come from reading source code, docs and nixpkgs. Anything that
needs a real Mac is listed under "Open, for the probe". The probe in
`test/darwin-probe/` checks those things; run it before building on any of
this.

Source versions read:

- microvm.nix at cbox's pin `4876e2a` (2026-10-24) and at `b3d2fae`
  (2026-12-01), the same for everything below.
- vfkit 0.6.4 upstream; nixpkgs has 0.6.3.
- gvisor-tap-vsock/gvproxy 0.9.1 (also in nixpkgs).
- Lima 2.3.1.
- nix-darwin master.
- vibe (lynaghk/vibe) at `6b26ac2`.

## Conclusion

A port is feasible, and microvm.nix stays. It already supports darwin hosts
through its vfkit runner, which uses Apple's Virtualization.framework. It also
has a QEMU+HVF runner, but that one is a worse fit; see the end of this file.
What has to change is everything cbox runs beside the hypervisor, because all
of it is Linux-only: virtiofsd, passt, vhost-vsock with `socat VSOCK-CONNECT`,
fw_cfg, the memfd backend and `systemd-inhibit`. Replacements exist and are in
nixpkgs for `aarch64-darwin`.

Estimated size:

- Nix: about 100–200 lines.
- Host Rust: about 300–600 lines, best behind a small backend layer.
- Guest Rust: about 50–150 lines.

The open risk is security, not effort. Apple's virtiofs server replaces
virtiofsd's `pivot_root` sandbox, and its symlink behaviour is undocumented.
`race.guest-swap` in the probe is the check for it.

## Hard requirements

- **Apple Silicon only.** nixpkgs 26.05 is the last release with
  `x86_64-darwin` (`rl-2605.section.md`). microvm.nix dropped it
  (commit `b86a651`), and so did Apple's Containerization.
- **A Linux builder.** The guest (`aarch64-linux`, an erofs image of several
  GB) can't be built on darwin. Options: nix-darwin `nix.linux-builder`,
  nix-rosetta-builder, Determinate's native builder, or a remote machine. The
  linux-builder's default disk is probably too small for the full image.
- **Code signing is not a blocker.** nixpkgs ad-hoc signs vfkit from the
  store with `com.apple.security.virtualization`
  (`codesign --entitlements vf.entitlements -f -s -`). Only bridged
  networking would need `com.apple.vm.networking`, which Apple has to grant,
  and cbox doesn't need bridged networking. vibe signs itself at runtime
  instead, which would fail on a read-only store path, so don't copy that.
- **Chrome.** nixpkgs' `google-chrome` now lists `aarch64-linux`, so the
  guest's package list works on arm64.

## What replaces each Linux piece

| Linux today | On macOS | How |
|---|---|---|
| QEMU + KVM, microvm.nix's qemu runner | vfkit, microvm.nix's vfkit runner | `microvm.hypervisor = "vfkit"`. It boots the uncompressed aarch64 `Image` with `--bootloader linux,...`. The erofs store disk and raw volumes work unchanged. |
| virtiofsd (`--sandbox=namespace`, uid translation) | Apple's virtiofs inside Virtualization.framework | `--device virtio-fs,sharedDir=DIR,mountTag=work`. No separate process, no read-only flag in vfkit (Virtualization.framework itself has `readOnly`), no uid options. |
| passt `--no-map-gw --dns-forward 169.254.1.1` | gvproxy | `gvproxy -config FILE -listen-vfkit unixgram://RUN/net.sock` and `--device virtio-net,unixSocketPath=RUN/net.sock,mac=...`. Always pass a config file; see below. |
| ssh over vhost-vsock, `ProxyCommand=socat - VSOCK-CONNECT:CID:22` | vfkit's vsock to unix socket bridge | `--device virtio-vsock,port=22,socketURL=RUN/ssh.sock,connect`, with `ProxyCommand=socat - UNIX-CONNECT:RUN/ssh.sock`. `connect` is the host-to-guest direction. No CIDs. The guest's `vsock::22` sshd socket is unchanged. |
| fw_cfg (`cred/` → `-fw_cfg name=opt/cbox/X,file=...`) | A read-only raw disk holding a tar archive | `--device virtio-blk,path=RUN/cred.img,deviceId=cboxcred,readonly`. The guest reads `/dev/disk/by-id/virtio-cboxcred`. The host needs no mkfs and nothing goes in argv. Other candidates: a second virtiofs share that root mounts and unmounts, or vfkit's `--ignition`, served over vsock. |
| memfd memory backend | Nothing | Devices run inside the framework. |
| `systemd-inhibit ... cat` (`awake.rs`) | `caffeinate -i cat` | Same trick: the inhibitor lasts as long as the pipe from cbox. |
| `vncviewer` | tigervnc (`platforms.unix`) or `open vnc://127.0.0.1:PORT` | The VNC-over-ssh tunnel is platform-neutral. |

### Pitfalls found in microvm.nix's vfkit runner

These are confirmed by evaluating the probe's runner for `aarch64-darwin` and
reading the generated `microvm-run`, or by reading vfkit's source.

1. **`extraArgsScript` arguments are lost while `microvm.socket` is set,** and
   it is set by default to `<hostName>.sock`.
   - With a socket, the runner runs
     `bash -c 'SOCKET_ABS=...; exec vfkit ... --restful-uri ...' ${runtime_args}`.
   - The runtime args become the script's `$0 $1 ...`, which it never passes
     on. vfkit starts without the shared directory, network, vsock or
     credentials, and nothing reports an error.
   - Workaround: set `microvm.socket = null` and pass
     `--restful-uri unix://RUN/vfkit.sock` in the runtime args yourself, as
     the probe does.
   - Upstream fix: add `"$@"` to the inner `exec` and pass a `$0`.
2. **vfkit refuses to start without a tty on stdin.**
   - The runner always adds `--device virtio-serial,stdio` without
     `graphics.enable`.
   - vfkit's `setRawMode(os.Stdin)` calls `tcgetattr` and fails on a file or
     `/dev/null` (`pkg/vf/virtio.go`).
   - cbox spawns its hypervisor with output to `console.log` and no tty, so
     it has to run the runner on a pty, as the probe's
     `host_helper.py console` does.
   - Upstream fix: an option for `virtio-serial,logFilePath=...`.
3. **The runner refuses `microvm.vsock.cid` and `microvm.credentialFiles`
   with vfkit** ("not yet implemented"). cbox uses neither: it adds both
   through `extraArgsScript`, which the runner splices in for every
   hypervisor (`lib/runner.nix`).
4. **The `-m`/`-smp` substitution in `package.nix` is QEMU-specific.** The
   `--replace-fail` targets become vfkit's `--cpus N --memory MIB`. vfkit
   needs no shared-memory backend sized to match.
5. **Volumes are created on the host by `vmHostPackages`' coreutils and
   e2fsprogs**, so `truncate` and `mkfs.ext4` run on darwin. `chattr +C`
   fails there and is ignored (`|| true`). vfkit opens relative image paths
   against the working directory, which the session directory already is.
6. **`microvm-shutdown` for vfkit doesn't work.** It pipes the bare JSON
   `{"state": "Stop"}` into the socket through socat, with no HTTP request
   line. vfkit serves its REST API with gin's `RunUnix`, which is Go's
   `net/http` on a unix listener (`pkg/rest/rest.go`).
   - Tested on Linux against a Go `net/http` server with the same
     `POST /vm/state` route, not against vfkit itself.
   - microvm.nix's exact command gets `HTTP/1.1 400 Bad Request` and never
     reaches the handler. The probe's curl reaches it with the body intact.
   - The probe uses
     `curl --unix-socket RUN/vfkit.sock -X POST -d '{"state":"Stop"}' http://vfkit/vm/state`,
     with `HardStop` as the fallback; `host.shutdown` checks that on a real
     vfkit.
   - Upstream fix: send a real request, e.g. with curl or
     `socat` plus a request line and `Content-Length`.
   - **Impact on cbox: small.**
     - With `socket = null` the script isn't used at all. `Session::drop`
       already falls through to `terminate()` when `microvm-shutdown`
       fails, and `cbox stop` needs a darwin path either way.
     - On SIGTERM vfkit calls `RequestStop` (a graceful guest shutdown),
       waits 5 s, then force-stops (`cmd/vfkit/main.go`, `shutdownFunc`).
       So `terminate()`, which sends SIGTERM and then SIGKILL after 5 s,
       already shuts down gracefully, as long as cbox signals vfkit itself
       and not a pty wrapper that doesn't forward the signal.
     - The guest's disks are deleted anyway. What a shutdown that is too
       short could lose is writes to `/work` still cached in the guest,
       and only if Apple's virtiofs negotiates writeback caching. That is
       unknown.
     - On darwin, give the guest a grace period like Linux's 20 s, by
       REST `Stop` or SIGTERM and waiting on the pid. `host.shutdown`
       shows whether NixOS honours `RequestStop` at all.

### gvproxy, configured like passt

- **Always pass a config file.** Without one, gvproxy applies "default mode":
  - a forward from the host's `127.0.0.1:2222` to the guest's port 22, which
    every local user can reach and which two boxes would fight over
  - `docker.internal` and `containers.internal` DNS zones
  - the host's DNS search domains
  - NAT from `192.168.127.254` to the host's `127.0.0.1`

  (`cmd/gvproxy/config.go`, `GvproxyConfigure`.)
- **Host loopback.** Copy Lima's `hostLoopback: false` table
  (`pkg/networks/usernet/gvproxy.go`, `natTable`):
  `nat: {GATEWAY: 0.0.0.1, 0.0.0.0: 0.0.0.1}`. The forwarder dials, from the
  host, whatever the guest addressed. The host takes the gateway's address
  and `0.0.0.0` as its own loopback, and `0.0.0.1` has no route, so those
  dials fail fast. The gateway still answers DNS.
- **No destination filter.** The TCP and UDP forwarders dial anything except
  169.254/16, and that only unless `ec2MetadataAccess` is set. The Mac's LAN
  address therefore reaches its services bound to `0.0.0.0`, and the LAN is
  reachable. That matches passt today. cbox's LAN block lives in the guest's
  nftables, and stays there.
- **Conflict with cbox's egress table.**
  - `cbox-egress` rejects 192.168.0.0/16, which contains gvproxy's default
    subnet `192.168.127.0/24`, including the gateway that answers DNS.
  - It only accepts DNS to `169.254.1.1`.
  - Either give gvproxy a subnet whose gateway is `169.254.1.1` (untested;
    gvproxy's 169.254/16 block applies to forwarded flows, not to its own
    gateway services), or allow DNS to the gateway in that table.
  - The probe runs without the table.
- **Avoid plain VZ NAT** (`VZNATNetworkDeviceAttachment`, vfkit's
  `virtio-net,nat`). vibe dropped it after packet loss with several VMs and
  whenever the host's network changed (lynaghk/vibe#27). The probe's
  `--net vznat` exists only for comparison.

## What changes in cbox

**Nix**

- `flake.nix`:
  - add `aarch64-darwin`, with the guest's `nixpkgs.hostPlatform` mapped to
    `aarch64-linux`
  - add a `darwinModules.default`
  - `vmHostPackages = pkgs` is already set
- `module.nix`: works under nix-darwin almost as it is. nix-darwin has
  `nixpkgs.flake.source`. The nixpkgs date comes from
  `system.nixpkgsVersionSuffix` instead of `system.nixos.versionSuffix`.
- `guest.nix` on darwin:
  - `hypervisor = "vfkit"` and `socket = null`
  - drop `qemu.extraArgs` (the passt netdev) and `qemu_fw_cfg`
  - mount `/work` itself, since vfkit's `sharedDir` changes per session and
    belongs in the runtime args, not `microvm.shares`
  - remove the `/sys/firmware/qemu_fw_cfg` path
  - adjust the egress table (above)
- `package.nix`:
  - vfkit's `--cpus`/`--memory` substitution
  - the wrapper PATH: gvproxy, socat and openssh instead of passt, virtiofsd
    and the vsock socat
  - `meta.platforms`

**Host Rust (`crates/cbox`)**

- `boot.rs`:
  - check for Darwin on arm64 instead of `/dev/kvm` and `/dev/vhost-vsock`
  - start gvproxy with its config instead of virtiofsd and passt
  - run the runner on a pty (pitfall 2)
- `cred.rs`:
  - vfkit-syntax runtime args
  - pack `cred/` into `cred.img`
  - `discard` deletes the image once the guest is up
- `ssh.rs`: the ProxyCommand goes to `RUN/ssh.sock`. `session::cid` goes
  away on darwin.
- `session.rs`:
  - macOS has no `XDG_RUNTIME_DIR`. Fall back to `$TMPDIR` (per user and
    0700) or `~/Library/Caches`.
  - macOS caps unix socket paths at 104 bytes:
    `$TMPDIR/cbox/<31-char id>/ssh.sock` is close.
  - Shut down through REST instead of `microvm-shutdown` (pitfall 6).
- `awake.rs`: `caffeinate`.
- `commands.rs` (`view`): the viewer.
- `sys.rs`: `uid_gid` existed only for virtiofsd's translation.
- `size.rs`: the "exactly 2G hangs" check is for QEMU's microvm machine only.

**Guest Rust (`crates/cbox-guest`)**

- `setup.rs` reads the session's entries from the credential disk instead of
  fw_cfg. CLAUDE.md lets the `cred/` format change on both sides in one
  commit, since `cred/` crosses only at boot.
- Possibly uid handling for the share. See `own.*` below.

**cbox-protocol**

- The credential disk's device id and archive layout.

## Open, for the probe

| Question | Probe check | If it goes wrong |
|---|---|---|
| Can the guest escape the share through a symlink, by `l*` operations or by swapping a directory it holds an fd on? | `sym.*`, `race.guest-swap`, `host.outside-unchanged`, `host.race-escapes` | Apple's virtiofs isn't a boundary. Options: drive Virtualization.framework from cbox, or use krunkit/libkrun's open-source virtiofs. For context: Docker's own host virtiofs server had a symlink-swap escape, CVE-2026-77179 (from the survey, not checked). |
| What uid do host files show, and what do guest writes become? | `own.*`, `host.own-*` | Build the agent's uid from the host user's, or use an idmapped mount (`own.idmap-mount`). |
| Does `deviceId` give `/dev/disk/by-id/virtio-<id>`? | `cred.disk` | Find the disk by its contents, as the probe's fallback does. |
| Does inotify see host changes? | `coherence.inotify` | File watchers in the box have to poll. Worth a README line. |
| Case-insensitive APFS? | `names.case` | A git repo with `Foo` and `foo` breaks in the box, as it does on the Mac itself. Warn about it. |
| Is the NAT table enough to keep the host's loopback away? | `net.host-loopback-via-*` | Patch gvproxy or write cbox's own userspace stack. |
| Does REST `Stop` shut the guest down cleanly? | `host.shutdown` | `HardStop` after a timeout. |
| virtiofs speed against vibe's 9p numbers | `perf.share` | Informs whether to move build dirs off the share, as `cbox.rust` already does. |

## Alternatives, and why they rank lower

- **cbox's own Virtualization.framework launcher in Rust**
  (`objc2-virtualization` 0.3.2, as vibe does).
  - More control: named virtio-console ports for secrets, so no credential
    disk; vsock in-process; `VZSharedDirectory(readOnly:)`; macOS 26 vmnet
    networks; no pty problem.
  - Costs several hundred lines of objc2 and run-loop code, plus signing
    cbox's own binary in `postInstall`.
  - The best second step, once vfkit has proven the design.
- **vibe itself is not a model for security:**
  - EFI-booted Debian, driven by typing into the serial console
  - environment variables "passed" by typing `export` lines
  - everything runs as root
  - in-process gvisor-tap-vsock that deliberately maps its gateway to the
    host's loopback
  - no ssh and no vsock

  Its README notes that QEMU's 9p took more than 10 minutes for
  `mise use node` where virtiofs took 5 s.
- **krunkit / libkrun.**
  - Fast boot, and an open-source virtiofs (ownership kept in xattrs,
    `O_NOFOLLOW`), though its docs say not to treat the export path as a
    sandbox.
  - The krunkit CLI only boots EFI, and nixpkgs has only `krunkit` and
    `libkrun-efi` on darwin, not the library.
  - Its TSI networking connects from the host's own network context.
- **QEMU + HVF (microvm.nix's other darwin runner).**
  - It keeps fw_cfg.
  - But it has no virtiofs: virtiofsd isn't ported to macOS, and QEMU 11.1
    reportedly broke vhost-user there. That leaves 9p.
  - No vhost-vsock, and slirp can't hide the host's loopback.
- **Apple `container` / Containerization.** Built around OCI images and
  `vminitd`, best on macOS 26. A poor fit for a NixOS erofs image.
- **Lima** (`vmType: vz`, `hostLoopback: false`, ssh over vsock with
  systemd ≥ 256).
  - It has the right pieces, and its gvproxy table is the one this port
    copies.
  - But it is built around persistent instances and YAML state, which is
    slower and more opaque than a throwaway vfkit process.
- **Not suitable:**
  - Tart, UTM, OrbStack, Docker Sandboxes, Lume: proprietary, GUI-oriented
    or not embeddable.
  - Firecracker, cloud-hypervisor, crosvm: KVM only.
  - google/alioth: experimental, though it runs on HVF and microvm.nix has a
    runner for it.
  - Seatbelt sandboxes (Claude Code's `srt`, Codex): no VM.
- **Agent-sandbox projects** (microsandbox, smolvm, shuru): references for
  later, for egress allowlists and credentials replaced by placeholders, not
  as a base.

## Suggested order

1. Run the probe in all three network modes and record the results here.
2. If `race.guest-swap`, `sym.*` and `host.outside-unchanged` pass, port with
   vfkit as above. Send microvm.nix the fixes for pitfalls 1, 2 and 6
   upstream, or carry patches meanwhile.
3. If they fail, write cbox's own Virtualization.framework launcher, or
   evaluate libkrun's virtiofs, before porting anything else.
