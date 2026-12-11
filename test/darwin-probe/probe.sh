#!/usr/bin/env bash
# What a cbox port to macOS depends on, checked on a real Mac: boot one guest
# through microvm.nix's vfkit runner, wired as cbox would wire it, let it run
# guest_probe.py, then judge what landed on the host. README.md says what
# each check means; darwin-port.md is why.
#
# Run on an Apple Silicon Mac with Nix and a Linux builder:
#
#   test/darwin-probe/probe.sh [--net cbox|gvproxy-default|vznat] [--keep] [FLAKE]
#
# --net picks the guest's network: gvproxy with the NAT table cbox would use
# (default), gvproxy as it comes (no config file; its ssh forward off), or
# vfkit's own NAT. FLAKE is the cbox whose nixpkgs and microvm.nix to use,
# this checkout by default. --keep leaves the scratch directory behind.
#
# Exits 0 when nothing FAILed, 1 otherwise, 2 when it could not run.
set -u

net=cbox
keep=0
flake=
while [ $# -gt 0 ]; do
  case $1 in
    --net) net=${2:?--net needs a value}; shift 2 ;;
    --net=*) net=${1#--net=}; shift ;;
    --keep) keep=1; shift ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
    *) flake=$1; shift ;;
  esac
done
case $net in cbox|gvproxy-default|vznat) ;; *) echo "probe: unknown --net $net" >&2; exit 2 ;; esac
if [ "$(uname -s)/$(uname -m)" != Darwin/arm64 ]; then
  echo "probe: this runs on an Apple Silicon Mac" >&2
  exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
flake=${flake:-git+file://$(git -C "$here" rev-parse --show-toplevel)}

echo "probe: building the guest (aarch64-linux, needs a Linux builder) and host tools from $flake"
out=$(PROBE_FLAKE=$flake PROBE_GUEST=$here/guest.nix nix build --no-link --print-out-paths --impure --expr '
  let
    f = builtins.getFlake (builtins.getEnv "PROBE_FLAKE");
    pkgs = f.inputs.nixpkgs.legacyPackages.${builtins.currentSystem};
    guest = import (f.inputs.nixpkgs + "/nixos/lib/eval-config.nix") {
      system = null;
      modules = [
        f.inputs.microvm.nixosModules.microvm
        (/. + builtins.getEnv "PROBE_GUEST")
        {
          nixpkgs.hostPlatform = "aarch64-linux";
          microvm.vmHostPackages = pkgs;
        }
      ];
    };
  in
    pkgs.linkFarm "cbox-darwin-probe" [
      {name = "runner"; path = guest.config.microvm.declaredRunner;}
      {
        name = "tools";
        path = pkgs.buildEnv {
          name = "cbox-darwin-probe-tools";
          paths = with pkgs; [curl gnutar gvproxy openssh python3 socat vfkit];
        };
      }
    ]
') || {
  echo "probe: build failed. Without a Linux builder, enable one, e.g. nix.linux-builder.enable" >&2
  echo "       in nix-darwin, and give it room: the guest closure is about a GB." >&2
  exit 2
}
runner=$out/runner
tools=$out/tools/bin
py() { "$tools/python3" -I "$here/host_helper.py" "$@"; }

# Short and private: macOS limits unix socket paths to 104 bytes, and vfkit,
# gvproxy and ssh all put sockets in run/.
scratch=$(mktemp -d /tmp/cbp.XXXXXX) || exit 2
scratch=$(cd "$scratch" && pwd -P)
run=$scratch/run
cred=$scratch/cred
mkdir -m 700 "$run" "$cred"
results=$scratch/results.tsv
: >"$results"
echo "probe: scratch $scratch, network $net"

pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null; done
  wait 2>/dev/null
  if [ "$keep" = 1 ]; then
    echo "probe: kept $scratch"
  else
    rm -rf "$scratch"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

host() { printf 'RESULT\t%s\t%s\t%s\n' "$1" "$2" "$3" | tee -a "$results"; }

# ---------------------------------------------------------------- the host side
py layout "$scratch"
py snapshot "$scratch/outside" "$scratch/outside.before.json"
py serve "$scratch" &
pids+=($!)
for _ in $(seq 100); do [ -s "$scratch/ports" ] && break; sleep 0.05; done
read -r port_loop port_any <"$scratch/ports" || { echo "probe: host helper did not start" >&2; exit 2; }

iface=$(route -n get default 2>/dev/null | awk '/interface:/ {print $2}')
lan_ip=$( [ -n "$iface" ] && ipconfig getifaddr "$iface" 2>/dev/null)
lan_gw=$(route -n get default 2>/dev/null | awk '/gateway:/ {print $2}')

# ------------------------------------------------- credentials, as cbox would
"$tools/ssh-keygen" -q -t ed25519 -N '' -C probe -f "$run/client"
"$tools/ssh-keygen" -q -t ed25519 -N '' -C probe-host -f "$cred/ssh_host_ed25519_key"
printf 'cbox-probe %s\n' "$(cat "$cred/ssh_host_ed25519_key.pub")" >"$run/known_hosts"
rm "$cred/ssh_host_ed25519_key.pub"
cp "$run/client.pub" "$cred/authorized_keys"
cat >"$cred/probe.env" <<EOF
HOST_UID=$(id -u)
HOST_GID=$(id -g)
HOST_OUTSIDE=$scratch/outside
HOST_LAN_IP=$lan_ip
HOST_LAN_GW=$lan_gw
PORT_LOOP=$port_loop
PORT_ANY=$port_any
NET_MODE=$net
HOST_EPOCH=$(date +%s)
EOF
# A raw disk with a tar archive on it: no mkfs on the Mac, nothing in argv.
"$tools/tar" --format=ustar --owner=0 --group=0 -cf "$run/cred.img" -C "$cred" .
py pad "$run/cred.img" 1048576
rm -rf "$cred"

# ------------------------------------------------------------------ network
mac=5a:94:ef:e4:0c:ee
case $net in
  cbox)
    # Lima's hostLoopback=false table: the forwarder dials what the guest
    # asked for from the host, and the host takes the gateway's address and
    # 0.0.0.0 as its own loopback; 0.0.0.1 has no route, so those fail. No
    # forwards, no DNS zones, no search domains from the host.
    cat >"$run/gvproxy.yaml" <<EOF
log-level: info
stack:
  mtu: 1500
  subnet: 192.168.127.0/24
  gatewayIP: 192.168.127.1
  deviceIP: 192.168.127.2
  gatewayMacAddress: 5a:94:ef:e4:0c:dd
  dhcpStaticLeases:
    192.168.127.2: "$mac"
  nat:
    192.168.127.1: 0.0.0.1
    0.0.0.0: 0.0.0.1
  gatewayVirtualIPs:
    - 192.168.127.1
EOF
    "$tools/gvproxy" -config "$run/gvproxy.yaml" -listen-vfkit "unixgram://$run/net.sock" \
      -log-file "$run/gvproxy.log" &
    pids+=($!)
    netdev="--device virtio-net,unixSocketPath=$run/net.sock,mac=$mac"
    ;;
  gvproxy-default)
    "$tools/gvproxy" -listen-vfkit "unixgram://$run/net.sock" -ssh-port -1 \
      -log-file "$run/gvproxy.log" &
    pids+=($!)
    netdev="--device virtio-net,unixSocketPath=$run/net.sock,mac=$mac"
    ;;
  vznat)
    netdev="--device virtio-net,nat,mac=$mac"
    ;;
esac
if [ "$net" != vznat ]; then
  for _ in $(seq 100); do [ -S "$run/net.sock" ] && break; sleep 0.05; done
  [ -S "$run/net.sock" ] || { echo "probe: gvproxy did not start:" >&2; cat "$run/gvproxy.log" >&2; exit 2; }
fi

# --------------------------------------------------------------------- boot
# What extraArgsScript hands vfkit, as cred.rs's runtime-args would.
cat >"$run/runtime-args" <<EOF
--restful-uri unix://$run/vfkit.sock
--device virtio-fs,sharedDir=$scratch/share,mountTag=work
--device virtio-vsock,port=22,socketURL=$run/ssh.sock,connect
--device virtio-blk,path=$run/cred.img,deviceId=cboxcred,readonly
$netdev
EOF

t0=$(date +%s)
# On a pty: vfkit's stdio console refuses to start without one.
(cd "$run" && PATH=$tools:$PATH exec "$tools/python3" -I "$here/host_helper.py" \
  console "$run/console.log" -- "$runner/bin/microvm-run") </dev/null >"$run/runner.log" 2>&1 &
vm=$!
pids+=("$vm")

ssh_box() {
  "$tools/ssh" -F /dev/null -i "$run/client" \
    -o IdentitiesOnly=yes -o IdentityAgent=none \
    -o UserKnownHostsFile="$run/known_hosts" -o GlobalKnownHostsFile=/dev/null \
    -o HostKeyAlias=cbox-probe -o StrictHostKeyChecking=yes \
    -o "ProxyCommand=$tools/socat - UNIX-CONNECT:$run/ssh.sock" \
    -o BatchMode=yes -o ConnectTimeout=5 -o LogLevel=ERROR \
    root@cbox-probe "$@"
}

echo "probe: booting; the guest's checks take a few minutes"
ssh_ok=0
deadline=$((t0 + 180))
while [ "$(date +%s)" -lt "$deadline" ]; do
  kill -0 "$vm" 2>/dev/null || break
  if ssh_box true </dev/null 2>/dev/null; then ssh_ok=1; break; fi
  sleep 1
done
if [ "$ssh_ok" = 1 ]; then
  host host.ssh-over-vsock PASS "ssh with a pinned host key over vfkit's vsock socket, $(( $(date +%s) - t0 )) s after launch"
else
  host host.ssh-over-vsock FAIL "no ssh over $run/ssh.sock within 180 s"
fi

deadline=$(( $(date +%s) + 900 ))
while ! grep -q PROBE-END "$run/console.log" 2>/dev/null; do
  if ! kill -0 "$vm" 2>/dev/null; then
    host host.vm FAIL "vfkit exited before the probe finished"
    break
  fi
  if [ "$(date +%s)" -ge "$deadline" ]; then
    host host.vm FAIL "the probe did not finish within 15 minutes"
    break
  fi
  sleep 2
done
tr -d '\r' <"$run/console.log" | grep '^RESULT' >>"$results"
if [ "$ssh_ok" = 1 ]; then
  n=$(ssh_box wc -l /run/probe/results.jsonl </dev/null 2>/dev/null | awk '{print $1}')
  host host.ssh-fetch INFO "${n:-no} result lines fetched back over ssh"
fi

# ----------------------------------------------------------------- shutdown
t1=$(date +%s)
"$tools/curl" -s --unix-socket "$run/vfkit.sock" -X POST -d '{"state":"Stop"}' http://vfkit/vm/state >/dev/null
stopped=0
for _ in $(seq 60); do kill -0 "$vm" 2>/dev/null || { stopped=1; break; }; sleep 0.5; done
if [ "$stopped" = 1 ]; then
  host host.shutdown PASS "REST Stop shut the guest down in $(( $(date +%s) - t1 )) s"
else
  "$tools/curl" -s --unix-socket "$run/vfkit.sock" -X POST -d '{"state":"HardStop"}' http://vfkit/vm/state >/dev/null
  sleep 2
  host host.shutdown WARN "REST Stop did nothing in 30 s; HardStop used"
fi
wait "$vm" 2>/dev/null

# Stop the helper before judging, so the race directory is back in place.
kill "${pids[0]}" 2>/dev/null
wait "${pids[0]}" 2>/dev/null
py snapshot "$scratch/outside" "$scratch/outside.after.json"
py compare "$scratch/outside.before.json" "$scratch/outside.after.json" | tee -a "$results"
py judge "$scratch" "$net" | tee -a "$results"

# ------------------------------------------------------------------ verdict
echo
echo "probe: summary ($net); full console in $run/console.log with --keep"
awk -F'\t' '{printf "  %-5s %-34s %s\n", $3, $2, $4}' "$results"
cp "$results" "$here/results-$net.tsv"
echo "probe: results also in $here/results-$net.tsv"
if awk -F'\t' '$3 == "FAIL" {found = 1} END {exit !found}' "$results"; then
  echo "probe: some checks FAILED"
  exit 1
fi
echo "probe: nothing failed"
