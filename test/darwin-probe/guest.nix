# The probe's guest: the smallest NixOS that boots the way a cbox box would
# on a Mac, through microvm.nix's vfkit runner, and checks what the port
# depends on (darwin-port.md). Not cbox's nix/guest/default.nix: none of the
# box's own setup, only the transport pieces under test, so a failure points
# at the platform and not at cbox.
#
# Like cbox, everything that changes per run reaches vfkit through
# `runtime-args` in the run directory (extraArgsScript): the shared
# directory, the network, the vsock port, the credential disk and the REST
# socket. probe.sh writes it.
{
  lib,
  pkgs,
  ...
}: let
  probe = pkgs.writeScriptBin "cbox-probe" (
    "#!${pkgs.python3.interpreter} -I\n" + builtins.readFile ./guest_probe.py
  );
in {
  system.stateVersion = lib.trivial.release;
  networking.hostName = "cbox-probe";

  microvm = {
    hypervisor = "vfkit";
    vcpu = 2;
    mem = 2048;
    # A volume the runner creates on the Mac, with the host's mkfs.ext4, as
    # cbox's store and home volumes would be.
    volumes = [
      {
        image = "home.img";
        label = "probe-home";
        mountPoint = "/home";
        size = 4096;
        mkfsExtraArgs = ["-q" "-m" "0" "-E" "lazy_itable_init=1,lazy_journal_init=1"];
      }
    ];
    # Off, though it defaults to "<hostName>.sock": with a socket the vfkit
    # runner wraps vfkit in `bash -c '... exec vfkit ...'`, and the
    # arguments extraArgsScript prints land after the script as $0, $1...,
    # which it never passes on (see darwin-port.md). probe.sh passes
    # --restful-uri itself.
    socket = null;
    extraArgsScript = "${pkgs.writeShellScript "probe-runtime-args" ''
      exec ${pkgs.coreutils}/bin/cat runtime-args
    ''}";
    kernelParams = ["systemd.ssh_auto=no"];
  };

  boot.kernelModules = ["vmw_vsock_virtio_transport"];

  fileSystems."/work" = {
    device = "work";
    fsType = "virtiofs";
    options = ["nofail"];
  };

  users = {
    mutableUsers = false;
    allowNoPasswordLogin = true;
    users.root.hashedPassword = "!";
    # cbox's agent.
    users.agent = {
      isNormalUser = true;
      uid = 1000;
      group = "users";
    };
    # The uid of the first user on most Macs, to see whether matching the
    # host's uid is enough. A system user only because NixOS refuses a
    # normal one below 1000; the probe just setuid()s to it.
    users.mac = {
      isSystemUser = true;
      uid = 501;
      group = "users";
    };
  };

  # The credential channel under test: a raw read-only disk holding a tar
  # archive, which vfkit attaches with deviceId=cboxcred. The by-id name is
  # what cbox would rely on; scanning the disks for the archive is only the
  # fallback that lets the rest of the probe run if it isn't there.
  systemd.services.probe-cred = {
    wantedBy = ["multi-user.target"];
    before = ["sshd.socket" "cbox-probe.service"];
    path = [pkgs.coreutils pkgs.gnutar];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      install -d -m 700 /run/probe-cred
      src=
      for _ in $(seq 100); do
        if [ -e /dev/disk/by-id/virtio-cboxcred ]; then
          src=/dev/disk/by-id/virtio-cboxcred
          break
        fi
        sleep 0.1
      done
      if [ -z "$src" ]; then
        for dev in /dev/vd?; do
          if tar -tf "$dev" ./probe.env >/dev/null 2>&1; then
            src=$dev
            break
          fi
        done
      fi
      if [ -z "$src" ]; then
        echo "probe-cred: no credential disk found" >/dev/console
        exit 0
      fi
      tar -xf "$src" -C /run/probe-cred --no-same-owner
      chmod 600 /run/probe-cred/ssh_host_ed25519_key
      readlink -f "$src" >/run/probe-cred/.device
      echo "$src" >/run/probe-cred/.source
    '';
  };

  # ssh over vsock, as cbox does it, but as root: this guest has no agent
  # session to protect, and the probe needs root anyway.
  services.openssh = {
    enable = true;
    startWhenNeeded = true;
    hostKeys = [];
    authorizedKeysInHomedir = false;
    authorizedKeysFiles = ["/run/probe-cred/authorized_keys"];
    settings = {
      AllowUsers = ["root"];
      KbdInteractiveAuthentication = false;
      PasswordAuthentication = false;
      PermitRootLogin = "prohibit-password";
    };
    extraConfig = "HostKey /run/probe-cred/ssh_host_ed25519_key";
  };
  systemd.sockets.sshd.socketConfig.ListenStream = lib.mkForce "vsock::22";

  # DNS from DHCP, whichever network the run uses. No egress filter: the
  # probe measures what the network itself lets through.
  networking = {
    useNetworkd = true;
    useDHCP = false;
    firewall.enable = false;
  };
  systemd.network = {
    wait-online.enable = false;
    networks."10-uplink" = {
      matchConfig.Type = "ether";
      networkConfig.DHCP = "ipv4";
    };
  };

  systemd.services.cbox-probe = {
    wantedBy = ["multi-user.target"];
    after = ["probe-cred.service" "systemd-networkd.service"];
    unitConfig.RequiresMountsFor = ["/work" "/home"];
    path = with pkgs; [coreutils curl inotify-tools iproute2 util-linux];
    serviceConfig = {
      Type = "oneshot";
      ExecStart = lib.getExe probe;
      StandardOutput = "journal+console";
      StandardError = "journal+console";
    };
  };

  environment.systemPackages = [probe pkgs.python3];
}
