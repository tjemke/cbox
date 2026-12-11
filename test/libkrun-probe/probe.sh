#!/usr/bin/env bash
# Boot this box's own NixOS system (cbox's guest kernel, initrd and closure)
# under libkrun and under cloud-hypervisor, to see whether it comes up
# outside cbox's QEMU.
#
# Needs a box built with `cbox.kvm = true;` (the agent must be able to open
# /dev/kvm). Everything else it builds itself, into $WORK (default
# ~/libkrun-probe, a few GB: the store image is the size of the closure).
#
#   ./probe.sh prepare   build libkrun (with virtio-blk), cloud-hypervisor
#                        (with fw_cfg), the launcher, vmlinux, the erofs
#                        store image, empty disks and a session's cred/
#   ./probe.sh boot      boot under libkrun; console in $WORK/console.log
#   ./probe.sh boot-ch   boot under cloud-hypervisor; console in
#                        $WORK/console-ch.log
#   ./probe.sh ssh-ch    while boot-ch runs: log in over CH's vsock
#
# The guest gets the three disks cbox's fstab mounts by label (nix-store,
# cbox-store, cbox-home) and a virtiofs share tagged `work`. Under libkrun
# it gets no fw_cfg, so cbox-setup is expected to fail; what matters is how
# far systemd gets. Under cloud-hypervisor the cred/ entries go in through
# its fw_cfg device exactly as QEMU passes them, so cbox-setup should run
# unchanged and sshd should come up on vsock.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$HOME/libkrun-probe}
SYSTEM=$(readlink -f /run/booted-system)
mkdir -p "$WORK"

libkrun() {
  nix build --no-link --print-out-paths --impure --expr '
    let p = import (builtins.getFlake "nixpkgs") {};
    in p.libkrun.override { withBlk = true; }'
}

# nixpkgs builds 55.0 with the default features, and fw_cfg isn't one of
# them yet (it is on upstream main).
cloud_hypervisor() {
  nix build --no-link --print-out-paths --impure --expr '
    let p = import (builtins.getFlake "nixpkgs") {};
    in p.cloud-hypervisor.overrideAttrs (o: {
      cargoBuildFeatures = o.cargoBuildFeatures ++ ["fw_cfg"];
      # Two vfio unit tests fail inside a cbox box; nothing here uses vfio.
      doCheck = false;
    })'
}

prepare() {
  local lk ch
  lk=$(libkrun)
  echo "libkrun: $lk"
  ch=$(cloud_hypervisor)
  echo "cloud-hypervisor: $ch"
  ln -sfn "$ch" "$WORK/cloud-hypervisor"

  # A session's cred/, as cbox's cred.rs writes it: the box's host key, the
  # client's public key, and settings left at their defaults.
  rm -rf "$WORK/cred" "$WORK/client"*
  mkdir -p "$WORK/cred"
  ssh-keygen -q -t ed25519 -N '' -C cbox-probe-host -f "$WORK/cred/hostkey"
  rm "$WORK/cred/hostkey.pub"
  ssh-keygen -q -t ed25519 -N '' -C cbox-probe-client -f "$WORK/client"
  cp "$WORK/client.pub" "$WORK/cred/authorized_keys"
  echo '{}' >"$WORK/cred/settings"
  nix shell nixpkgs#rustc nixpkgs#gcc -c rustc --edition 2021 -O \
    -L "$lk/lib" -l krun -C "link-arg=-Wl,-rpath,$lk/lib" \
    "$here/krun-boot.rs" -o "$WORK/krun-boot"

  # libkrun loads x86_64 kernels as ELF only: unpack vmlinux from the
  # bzImage's zstd payload.
  local off
  off=$(python3 -I -c '
import sys
d = open(sys.argv[1], "rb").read()
print(d.find(b"\x28\xb5\x2f\xfd"))' "$SYSTEM/kernel")
  [ "$off" -ge 0 ] || { echo "no zstd payload in $SYSTEM/kernel" >&2; exit 1; }
  tail -c +$((off + 1)) "$SYSTEM/kernel" |
    nix shell nixpkgs#zstd -c zstd -dcq >"$WORK/vmlinux" 2>/dev/null || true
  file_magic=$(head -c 4 "$WORK/vmlinux" | od -An -tx1 | tr -d ' ')
  [ "$file_magic" = 7f454c46 ] || { echo "vmlinux is not ELF" >&2; exit 1; }
  rm -f "$WORK/initrd"
  cp "$SYSTEM/initrd" "$WORK/initrd"

  # The store image, as microvm.nix builds it: the system closure plus the
  # registration info named on the cmdline, at the image root, labelled
  # nix-store.
  local reginfo
  reginfo=$(grep -oE 'regInfo=[^ ]+' /proc/cmdline | cut -d= -f2)
  reginfo=${reginfo%/registration}
  # The box's Nix db doesn't list the closure-info path as valid (it's what
  # the db was loaded from), so add it by hand; it references nothing.
  { nix-store -qR "$SYSTEM"; echo "$reginfo"; } | sed 's|^/nix/store/||' >"$WORK/closure"
  rm -f "$WORK/store.erofs"
  tar -C /nix/store --numeric-owner -cf - -T "$WORK/closure" |
    nix shell nixpkgs#erofs-utils -c mkfs.erofs --quiet --tar=f -T 0 --all-root \
      -L nix-store "$WORK/store.erofs"

  local label size
  for d in cbox-store:16G cbox-home:4G; do
    label=${d%%:*}
    size=${d##*:}
    rm -f "$WORK/$label.img"
    truncate -s "$size" "$WORK/$label.img"
    nix shell nixpkgs#e2fsprogs -c mkfs.ext4 -q -L "$label" "$WORK/$label.img"
  done
  mkdir -p "$WORK/work"
  ls -la "$WORK"
}

boot() {
  # This box's own cmdline, with the serial console swapped for libkrun's
  # virtio console. QEMU's microvm machine announces its virtio-mmio devices
  # over ACPI, which loads virtio_mmio by modalias; libkrun lists them on the
  # cmdline instead, so the module has to be loaded by name.
  local cmdline
  cmdline=$(sed -E 's/(earlyprintk|console)=ttyS0 ?//g; s/8250\.nr_uarts=1 ?//; s/loglevel=[0-9]+ ?//' /proc/cmdline)
  cmdline="console=hvc0 loglevel=7 rd.modules_load=virtio_mmio,virtio_console systemd.show_status=1 $cmdline"
  echo "cmdline: $cmdline"
  : >"$WORK/console.log"
  echo "console: $WORK/console.log (tail -f it from another shell)"
  timeout --foreground "${TIMEOUT:-300}" "$WORK/krun-boot" \
    --kernel "$WORK/vmlinux" --initrd "$WORK/initrd" --cmdline "$cmdline" \
    --disk "nixstore:$WORK/store.erofs:ro" \
    --disk "rwstore:$WORK/cbox-store.img" \
    --disk "home:$WORK/cbox-home.img" \
    --fs "work:$WORK/work" \
    --mem "${MEM:-2048}" --cpus 2 --log-level "${LOG_LEVEL:-3}" \
    --console-log "$WORK/console.log" || echo "krun-boot exited: $?"
}

boot_ch() {
  # cbox's own cmdline as it is, apart from the console: CH's devices are
  # virtio-pci, found by modalias like QEMU's, and its fw_cfg sits where
  # QEMU's does (port 0x510, ACPI QEMU0002), so qemu_fw_cfg finds it.
  local cmdline items="" n
  cmdline=$(sed -E 's/(earlyprintk|console)=ttyS0 ?//g; s/8250\.nr_uarts=1 ?//; s/loglevel=[0-9]+ ?//' /proc/cmdline)
  cmdline="console=ttyS0 loglevel=7 systemd.show_status=1 $cmdline"
  echo "cmdline: $cmdline"
  for n in "$WORK"/cred/*; do
    items+="${items:+:}name=opt/cbox/$(basename "$n"),file=$n"
  done

  # virtiofsd as cbox runs it, except the sandbox: --sandbox=namespace needs
  # user namespaces, which a box built with cbox.nixSandbox off doesn't have.
  rm -f "$WORK/work.sock" "$WORK/vsock.sock"
  "$(nix build --no-link --print-out-paths nixpkgs#virtiofsd)/bin/virtiofsd" --socket-path="$WORK/work.sock" \
    --shared-dir="$WORK/work" --sandbox="${FSD_SANDBOX:-none}" --cache=auto \
    >"$WORK/virtiofsd.log" 2>&1 &
  fsd=$!
  trap 'kill "$fsd" 2>/dev/null || true' EXIT
  for _ in $(seq 100); do [ -S "$WORK/work.sock" ] && break; sleep 0.1; done

  : >"$WORK/console-ch.log"
  echo "console: $WORK/console-ch.log"
  timeout --foreground "${TIMEOUT:-300}" "$WORK/cloud-hypervisor/bin/cloud-hypervisor" \
    --kernel "$WORK/vmlinux" --initramfs "$WORK/initrd" --cmdline "$cmdline" \
    --cpus boot=2 --memory "size=${MEM:-2048}M,shared=on" \
    --disk "path=$WORK/store.erofs,image_type=raw,readonly=on" \
    "path=$WORK/cbox-store.img,image_type=raw" "path=$WORK/cbox-home.img,image_type=raw" \
    --fs "tag=work,socket=$WORK/work.sock" \
    --vsock "cid=3,socket=$WORK/vsock.sock" \
    --fw-cfg-config "items=[$items]" \
    --serial "file=$WORK/console-ch.log" --console off \
    || echo "cloud-hypervisor exited: $?"
}

# CH's vsock is Firecracker's hybrid kind: the host connects to a unix
# socket and asks for the guest port with a `CONNECT <port>` line. The `OK`
# line that comes back precedes ssh's banner, which ssh skips.
ssh_ch() {
  ssh -i "$WORK/client" -o UserKnownHostsFile=/dev/null \
    -o StrictHostKeyChecking=no \
    -o ProxyCommand="sh -c '{ printf \"CONNECT 22\\n\"; cat; } | socat - UNIX-CONNECT:$WORK/vsock.sock'" \
    agent@cbox "${@:-systemctl is-system-running; systemctl --failed --no-legend; ls -la /run/cbox}"
}

case ${1-} in
  prepare) prepare ;;
  boot) boot ;;
  boot-ch) boot_ch ;;
  ssh-ch) shift; ssh_ch "$@" ;;
  *) echo "usage: $0 prepare|boot|boot-ch|ssh-ch [cmd]" >&2; exit 2 ;;
esac
