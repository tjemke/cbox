# VM backends other than QEMU: findings

Investigated in December 2026, from inside a cbox that can't open
`/dev/kvm`, with no Mac. Everything below was read from source or run as far
as this box allows. Each claim says which: **ran** (executed here),
**source** (read in the code at the version named), **docs** (documentation
or secondary reports only). Nothing here has booted cbox's guest outside
QEMU yet; the probes in `test/` are ready for a box that can.

The question: which open-source virtualization stack could carry cbox's
NixOS guest besides microvm.nix with QEMU, ideally one that also runs on
Apple silicon under nix-darwin. `darwin-port.md` covers the vfkit route in
depth; this file covers the alternatives to it and refers to it rather than
repeating it.

Versions read: libkrun 1.19.8, cloud-hypervisor 55.0, passt
2026_07_16.090d739 (all as in this nixpkgs), objc2-virtualization 0.3.2,
microvm.nix at cbox's pin, systemd 262.

## Conclusion

- **Make the credential transport independent of fw_cfg first.** A
  read-only virtio-blk disk with a fixed serial carries `cred/` on every VMM,
  QEMU included. It is the one change every non-QEMU option needs, and it's
  small (see the estimates).
- **Linux: cloud-hypervisor is the only alternative worth having, and it is
  optional.** It boots cbox's kernel as-is, keeps virtiofsd and fw_cfg, and
  microvm.nix has a runner for it. What it gains over QEMU is a smaller VMM
  in Rust. Its weak point is networking: passt supports only QEMU, and
  passt over vhost-user with cloud-hypervisor is compatible on paper but
  nobody runs it.
- **macOS: Virtualization.framework,** through vfkit (darwin-port.md's plan)
  or cbox's own launcher in Rust. The launcher's API surface is now
  type-checked (`test/vz-launch/`). It costs more code than vfkit but has
  none of vfkit's pitfalls and gives read-only shares.
- **libkrun as one VMM for both platforms looks good but is worse on Linux
  than what cbox has.** Its virtiofs server runs inside the VMM process
  with no sandbox of its own and no uid translation, and both are what
  cbox's virtiofsd setup exists for. nixpkgs also has no darwin build of
  the library that boots a kernel directly. Keep it as the fallback if
  Apple's virtiofs fails `race.guest-swap` in `test/darwin-probe`.
- **Nothing in the agent-sandbox projects replaces the VM layer.** They boot
  their own kernel or their own init, so cbox's guest can't run on them
  (table at the end).

## What ties cbox to QEMU today

| Piece | Where | Under another VMM |
|---|---|---|
| `cred/` as fw_cfg entries `opt/cbox/<name>` | `cred.rs` `runtime_args`, `cbox-guest` `setup.rs` `Entries`, `boot.kernelModules` | CH: unchanged. libkrun, VZ: credential disk. |
| vhost-vsock with a per-session CID; `socat VSOCK-CONNECT` as ssh's ProxyCommand | `cred.rs`, `ssh.rs`, `session.rs` (`cid`) | CH: unix socket plus a `CONNECT 22` line. libkrun, VZ: plain unix socket. |
| passt over `-netdev stream` | `boot.rs` `start_helpers`, `nix/guest/default.nix` `qemu.extraArgs` | CH: passt `--vhost-user`. libkrun: same stream socket (`krun_add_net_unixstream`). macOS: gvproxy. |
| virtiofsd with `--sandbox=namespace` and uid/gid translation | `boot.rs` | CH: unchanged. libkrun, VZ: built-in server, neither feature. |
| microvm.nix runner, with `-m`/`-smp` patched into variables | `nix/package.nix`, `size.rs` | CH: same trick, other strings. libkrun, VZ: no runner; cbox passes sizes itself. |
| Shutdown through `microvm-shutdown` | `session.rs` `Drop` | CH: runner's API-socket shutdown. libkrun on Linux: no orderly shutdown call. VZ: `requestStop`. |

## The credential disk

Replaces fw_cfg as the carrier of `cred/`, on any VMM.

- **Host:** `cred.rs` writes the entries into one small image (a tar
  archive padded to 512 bytes is enough; the `tar` crate on both sides), and
  the VMM attaches it read-only with serial `cbox-cred`. QEMU:
  `-drive file=cred.img,if=none,readonly=on,id=cred -device
  virtio-blk-pci,drive=cred,serial=cbox-cred`; CH: `--disk
  ...,readonly=on,serial=cbox-cred` (microvm.nix's CH runner already passes
  `serial`); vfkit: `deviceId=`; VZ: `blockDeviceIdentifier`; libkrun:
  `krun_add_disk`'s block id.
- **Guest:** `cbox-setup` reads `/dev/disk/by-id/virtio-cbox-cred` instead of
  `/sys/firmware/qemu_fw_cfg/by_name/opt/cbox/*/raw`. Like the fw_cfg files,
  the device is root-only. **Source:** systemd 262's
  `60-persistent-storage.rules` line 58 makes `disk/by-id/virtio-<serial>`
  for `vd*`. VZ limits the identifier to 20 ASCII bytes, the virtio-blk
  serial size (objc2-virtualization's doc comment).
- **Never** pass secrets on the kernel command line, in a VMM's argv, or as
  SMBIOS OEM strings (microvm.nix's CH runner's only credential route,
  which ends up on CH's command line), or as libkrun's `krun_set_env`: all of
  those are readable by other users on the host or in the guest.
- Alternatives: on VZ, a named virtio-console port; libkrun also has named
  console ports (`krun_add_console_port_inout`). Both avoid the image file,
  but only work on one backend each.

## cloud-hypervisor (Linux)

- **Boot (ran, up to KVM):** `test/libkrun-probe/probe.sh boot-ch` passes
  cbox's kernel (PVH `vmlinux`; `CONFIG_PVH=y`), initrd, the three disks,
  virtiofsd's socket, vsock and all `cred/` entries as fw_cfg. CH parses and
  validates all of it, then stops at `CreateHypervisor(VmCreate(Permission
  denied))`. Devices are virtio-pci, found by modalias as under QEMU.
- **fw_cfg (source):** same port (0x510) and ACPI id (`QEMU0002`) as QEMU,
  items given as name and file, so cbox-guest's reader works unchanged. CH
  opens each file when it creates the VM and keeps the fd, so
  `cred::discard` stays correct. nixpkgs builds 55.0 without the `fw_cfg`
  feature: `cargoBuildFeatures = o.cargoBuildFeatures ++ ["fw_cfg"]`. The
  build also needed `doCheck = false` here (two VFIO tests fail in a box).
- **vsock (source):** Firecracker-style. The host connects to a unix socket
  and writes `CONNECT 22\n`; CH answers `OK <port>\n` before ssh's banner. No
  `/dev/vhost-vsock` needed. `probe.sh ssh-ch` does it with `sh` and
  `socat`; cbox would do it in a small subcommand as ssh's ProxyCommand.
- **Networking: the open risk.**
  - CH has no counterpart of QEMU's `-netdev stream`. The choices are a tap
    device (needs privileges) or vhost-user.
  - **Source:** passt's vhost-user backend insists only on
    `VIRTIO_F_VERSION_1`. CH's vhost-user-net frontend takes the
    intersection of features and fills in what passt lacks: it supplies the
    MAC, falls back to one queue pair without `MQ`, and uses
    `SET_MEM_TABLE` without `CONFIGURE_MEM_SLOTS`.
  - **Ran:** passt started with `--vhost-user --socket`. CH accepted
    `--net vhost_user=true,socket=...,vhost_mode=client` and stopped at KVM,
    before connecting. passt then quit because this box has no user
    namespaces.
  - **Docs:** passt's man page says "the only supported hypervisor is qemu".
    I found no report of passt with CH. So it is compatible by protocol, but
    unsupported.
- **microvm.nix:** has a CH runner (`lib/runners/cloud-hypervisor.nix`). It
  supports `volumes.*.serial`, an API socket for shutdown and
  `extraArgsScript`. It only knows tap and macvtap for networking, so passt
  goes in through `cloud-hypervisor.extraArgs`. It throws on
  `credentialFiles`, which cbox doesn't use.

## libkrun (Linux and macOS)

- **Boot (ran, up to KVM):** `probe.sh boot` with `krun-boot.rs` (a
  dependency-free launcher on libkrun's C API). Kernel, initrd, command line,
  three disks and the share are all accepted; it stops at `Error creating
  the Kvm object: Error(13)`.
  - x86_64 loads only an ELF `vmlinux`. `kernel.dev`'s `vmlinux`, which
    microvm.nix's CH runner already uses, would do.
  - Its devices are virtio-mmio listed on the command line, so `virtio_mmio`
    has to be loaded by name (`rd.modules_load=virtio_mmio,virtio_console`).
    This is where a boot is most likely to stall.
  - nixpkgs builds it without block devices: `libkrun.override { withBlk =
    true; }`.
- **API (source, `include/libkrun.h`):**
  - Networking: `krun_add_net_unixstream` speaks passt's stream protocol,
    so passt stays on Linux. With no network device at all libkrun falls
    back to TSI, which connects from the host's own network context, so
    cbox must always add one.
  - vsock: `krun_add_vsock(ctx, 0)` adds vsock with no TSI hijacking.
    `krun_add_vsock_port2(..., listen=true)` maps guest port 22 to a host
    unix socket. The implicit vsock must be disabled
    (`krun_disable_implicit_vsock`).
  - Shutdown: `krun_get_shutdown_eventfd` exists on macOS/aarch64 only. On
    Linux, cbox would ask the guest over ssh, then kill the process.
  - `krun_start_enter` turns the calling process into the VM, so the
    launcher is a child process, and its FFI needs `unsafe`, which the
    workspace forbids: it would be a crate outside that rule.
- **virtiofs (source), the reason it ranks below CH on Linux:**
  - It is served from inside the VMM process.
  - `PassthroughFs`'s own comment leaves confining it to the caller ("one
    way to accomplish this is via a combination of mount namespaces and the
    pivot_root system call"). cbox would have to build the sandbox that
    virtiofsd's `--sandbox=namespace` gives it today, around a process that
    also has to open the disks.
  - It has no uid translation. `krun_add_virtiofs3/4` take only `read_only`
    and a permission-semantics value, and only the macOS server reads that
    value.
- **macOS:** nixpkgs' `libkrun` is Linux-only; aarch64-darwin has
  `libkrun-efi` and `krunkit`. Booting cbox's kernel directly there means
  packaging plain libkrun for darwin.
- **upstream main** renames `krun_set_kernel` to `krun_payload_load_external`.

## Virtualization.framework (macOS)

Two routes over the same framework: vfkit as microvm.nix's runner
(darwin-port.md, with its six pitfalls), or cbox's own launcher.

- **Own launcher (ran: type-check):** `test/vz-launch/` is a 360-line
  launcher on objc2-virtualization 0.3.2. It covers:
  - boot: Linux boot loader with kernel, initrd and command line;
  - storage: block devices with identifiers, read-only ones included;
  - sharing: virtiofs;
  - networking: NAT or a gvproxy datagram fd;
  - devices: vsock, entropy and a console log;
  - ssh: a host unix socket bridged to guest vsock port 22.

  `./check.sh` passes `cargo check --target aarch64-apple-darwin --locked`.
  To make sure the check really type-checks, a deliberately wrong argument
  type was planted and caught. Not covered: linking (needs Apple's SDK),
  signing with `com.apple.security.virtualization`, running, a
  `VZVirtualMachineDelegate` (it polls `state`), and signal handling.
- Every framework call is `unsafe fn` in objc2, so this too is a crate
  outside the workspace's `unsafe_code = "forbid"`.
- **Apple's virtiofs** is the open security question for both routes:
  `race.guest-swap` in `test/darwin-probe` answers it on a Mac. Context:
  CVE-2026-77179 (CVSS 9.4, **docs**) was a symlink-swap escape in Docker
  Sandboxes' own virtiofs server on macOS, fixed in 0.42.0.

## Size estimates

Lines added plus removed, not net. They're estimates from reading the code
each change touches, not from writing it; take ±50%. For scale, cbox's host
crate is about 1,900 lines of Rust, `cbox-guest` about 2,100 and the Nix
about 1,350.

| Change | Nix | Rust, host | Rust, guest | Notes |
|---|---|---|---|---|
| 1. Credential disk, on QEMU | 5–15 | 80–130 | 50–90 | Includes `cbox-protocol`; adds `tar` to both sides. |
| 2. Backend layer (two VMMs side by side) | 20–40 | 150–250 | 0 | Mostly moving code out of `boot.rs`, `session.rs`, `ssh.rs`, `cred.rs`. Not needed if one VMM replaces another. |
| 3a. CH instead of QEMU on Linux | 40–70 | 60–130 | 0 | fw_cfg kept, so 1 isn't needed. Nix: runner choice, extraArgs, CH with `fw_cfg`, the size patching. Rust: passt `--vhost-user`, CH's fw_cfg flag, vsock `CONNECT` proxy, no per-session CID. |
| 3b. libkrun on Linux | 50–90 | 450–750 | 5–20 | Needs 1. Launcher crate 300–450; creating the ext4 volumes that microvm.nix's runner makes today 40–60; a mount-namespace jail for its virtiofs 80–150; shutdown 20–40. Guest: `virtio_mmio`. |
| 3c. libkrun on macOS, on top of 3b | 60–120 | 150–300 | 0 | Packaging libkrun for darwin, nix-darwin module and signing; host replacements for passt, virtiofsd and memfd. |
| 3d. Own VZ launcher on macOS | 100–200 | 650–1,100 | 0–20 | Needs 1 and 2. Launcher crate 500–800 (the sketch is 360, without delegate, signals or errors); the same host replacements as 3c 150–300. Nix: darwin-port.md's estimate for the module, the Linux builder and gvproxy, plus signing cbox's binary. |
| 3e. vfkit on macOS (darwin-port.md, for comparison) | 100–200 | 300–600 | 50–150 | Their numbers, which include 1 and 2. |

What the combinations come to:

| Path | Nix | Rust, host | Rust, guest |
|---|---|---|---|
| CH replaces QEMU, Linux only (3a) | 40–70 | 60–130 | 0 |
| QEMU on Linux, vfkit on macOS (3e) | 100–200 | 300–600 | 50–150 |
| QEMU on Linux, own VZ launcher on macOS (1 + 2 + 3d) | 125–255 | 880–1,480 | 50–110 |
| libkrun on both (1 + 2 + 3b + 3c) | 135–265 | 830–1,430 | 55–110 |

## Projects that can't carry cbox's guest

Checked for this survey; none boots a NixOS kernel, initrd and systemd with
three disks.

| Project | Why not | Basis |
|---|---|---|
| smolvm | Always libkrunfw's kernel and its own init as PID 1; never calls `krun_set_kernel`. | source |
| microsandbox | Kernel always from libkrunfw; kernel command line internal on purpose. | source |
| Shuru | Runs on macOS (VZ) and Linux (own rust-vmm VMM, experimental), takes `--kernel`/`--initrd`, but its command line is fixed (`console=hvc0 root=/dev/vda rw` plus a token), it attaches one disk, and it expects its own guest agent. | source |
| Tart | FSL-1.1-ALv2, not open source; boots Linux only through EFI. | source |
| Lima | Persistent named instances, cloud-init images. | docs, darwin-port.md |
| apple/container | macOS only, OCI images and `vminitd`. | docs |
| Firecracker | No virtiofs, no fw_cfg, Linux only. | docs |
| QEMU with HVF | Keeps fw_cfg but has no virtiofs or vsock on macOS. | source (microvm.nix) |
| Docker `sbx` | Proprietary ("All rights reserved"). | source |
| Daytona | Archived; development moved to a private codebase in June 2026. | source |
| Edera krata | GPL-2.0 and active (v0.0.25, 2026-10-27), but Xen, so Linux only. | source |
| Arrakis | AGPL-3.0, last push 2025-06-02, cloud-hypervisor underneath. | source |
| VibeBox | macOS only, last push 2026-02-18. | source |
| SPACE, CubeSandbox, E2B, OpenSandbox, agent-sandbox, Hyperlight | Fleet services or unikernels, Linux only. | docs |
| Deno Sandbox, Sprites, Vercel Sandbox, OrbStack | Hosted or proprietary. | docs |
| srt, claudebox, nono, Landrun, gVisor, devcontainers | No VM: the host's kernel. | docs |

## Still to do, on hardware

In a box built with `cbox.kvm = true;` (inside a cbox, since the probe boots
the system it runs in):

```sh
test/libkrun-probe/probe.sh prepare   # ~2 min, ~7 GB in ~/libkrun-probe
test/libkrun-probe/probe.sh boot      # libkrun; console in console.log
test/libkrun-probe/probe.sh boot-ch   # cloud-hypervisor; console-ch.log
test/libkrun-probe/probe.sh ssh-ch    # while boot-ch runs
```

- `boot` should get systemd up and fail `cbox-setup` (no fw_cfg). `boot-ch`
  should reach a login over vsock with `/run/cbox` populated.
- Neither has networking yet. Adding passt `--vhost-user` to `boot-ch` is
  the next probe step.
- On a Mac: `test/darwin-probe` for vfkit and Apple's virtiofs. Then
  `test/vz-launch` linked, signed and run against cbox's aarch64 image.
