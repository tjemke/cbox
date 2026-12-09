# cbox.memoryGuard: keep a command that runs out of memory from taking the
# session or the box down with it. The scopes and the tool cap are
# cbox-enter's (crates/cbox-guest/src/enter.rs); this hands it systemd-run
# and caps what they don't hold.
{
  config,
  lib,
  ...
}: let
  cfg = config.cbox.memoryGuard;
in {
  options.cbox.memoryGuard = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Keep a command that runs out of memory from taking the session or
        the box down with it. The box has no swap, so without this a build
        that outgrows its RAM stalls the whole guest for minutes before the
        kernel kills anything, and once sshd stops answering for long enough,
        `cbox` loses the box.

        Each session runs in a scope of its own under the agent's systemd
        user manager, with OOMPolicy=continue, and Claude Code is told to run
        its Bash commands in a memory cgroup next to that scope, capped at
        total memory minus max(2 GiB, 15%)
        (`CLAUDE_CODE_TOOL_MEMORY_LIMIT`). A command that outgrows the cap
        is killed by itself, and the agent is told so. Behind that, `user.slice`
        (every session, whatever harness runs in it) and `nix-daemon.service`
        (in-box Nix builds) are each capped at `sessionMax`.
      '';
    };
    sessionMax = lib.mkOption {
      type = lib.types.str;
      default = "90%";
      example = "10G";
      description = ''
        MemoryMax= for `user.slice` and for `nix-daemon.service`: a share
        of the box's memory, or a size. What is left over is the kernel's,
        and sshd's, so that the box keeps answering when one of the two runs
        into its cap. Keep it above the tool cap, or the tool cap is never
        the one that acts.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    cbox.enter.memoryGuard.systemdRun = "${config.systemd.package}/bin/systemd-run";

    # The backstop, for whatever Claude Code's tool cgroup doesn't hold:
    # another harness, MCP servers, a shell from `cbox attach`, and in-box
    # Nix builds, which nix-daemon runs in its own cgroup. Each cap leaves
    # the rest of the box to the kernel and sshd. Within a cap the kernel
    # kills the biggest process, which is the build far more often than the
    # harness. OOMPolicy=continue keeps nix-daemon up when one of its
    # builders goes; the build fails and says so. The user manager,
    # user@.service, already has OOMPolicy=continue from systemd itself.
    systemd.slices.user.sliceConfig.MemoryMax = cfg.sessionMax;
    systemd.services.nix-daemon.serviceConfig = {
      MemoryMax = cfg.sessionMax;
      OOMPolicy = "continue";
    };

    # First of the modules' notes, right after the ones about the box itself.
    cbox.extraNotes = lib.mkBefore ''
      - Memory is capped and there is no swap. Your Bash commands share one
        cap a little below the box's RAM (CLAUDE_CODE_TOOL_MEMORY_LIMIT, in
        bytes). A command killed by SIGKILL, or reported as killed at the tool
        memory limit, ran into it. Don't just run it again: build with less
        parallelism (`cargo build -j1`, `make -j1`, fewer test threads), build
        fewer targets at once, or tell the human the box needs more memory
        (`cbox --mem`). Big Rust crates can need many GiB for a single rustc.
    '';
  };
}
