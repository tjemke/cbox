# The options of the box itself, which default.nix implements. The optional
# parts with more than a few lines to them (rust.nix, python.nix, lsp.nix)
# declare theirs next to what they do.
{
  lib,
  pkgs,
  ...
}: {
  options.cbox = {
    guestPackage = lib.mkOption {
      type = lib.types.package;
      default = pkgs.callPackage ./package.nix {};
      defaultText = lib.literalExpression "cbox-guest, built from crates/cbox-guest";
      internal = true;
      description = "cbox's side in the box, for the modules in `imports` to call.";
    };
    enter.cargoTarget = lib.mkOption {
      type = lib.types.nullOr (lib.types.submodule {
        options = {
          root = lib.mkOption {type = lib.types.str;};
          retentionDays = lib.mkOption {type = lib.types.nullOr lib.types.ints.positive;};
        };
      });
      default = null;
      internal = true;
      description = ''
        Where cbox-enter puts a target dir for the session's rustc, and how
        long one no session uses is kept; set by cbox.rust (rust.nix).
      '';
    };
    enter.lsp = lib.mkOption {
      type = lib.types.nullOr (lib.types.submodule {
        options = {
          claude = lib.mkOption {type = lib.types.str;};
          marketplaces = lib.mkOption {type = lib.types.listOf lib.types.str;};
          waitSeconds = lib.mkOption {type = lib.types.ints.positive;};
        };
      });
      default = null;
      internal = true;
      description = ''
        What cbox-enter installs LSP plugins with for `cbox --lsp`; set by
        cbox.lsp (lsp.nix).
      '';
    };
    extraNotes = lib.mkOption {
      # Joined as they are: each bullet ends in a newline of its own, which
      # types.lines would follow with another, leaving a blank line.
      type = lib.types.separatedString "";
      default = "";
      internal = true;
      description = ''
        Bullets for the agent's ~/.claude/CLAUDE.md, from the modules in
        `imports`, after the ones about the box itself. Each ends in a
        newline.
      '';
    };
    claudeDefaultMode = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "auto";
      description = ''
        `permissions.defaultMode` seeded into the guest's ~/.claude/settings.json.
        Claude Code only honours "auto" from user settings. null leaves it unset.
      '';
    };
    claudeCode = {
      package = lib.mkPackageOption pkgs "claude-code" {
        extraDescription = ''
          It moves fast and nixpkgs lags behind, so this is the one to take from
          a newer nixpkgs without moving the rest of the box along.
        '';
      };
      settings = lib.mkOption {
        type = (pkgs.formats.json {}).type;
        default = {};
        example = {
          model = "opus";
          includeCoAuthoredBy = false;
        };
        description = ''
          The guest's ~/.claude/settings.json, seeded fresh into every box.
          Definitions from several modules merge, lists included, so a hook
          defined here runs alongside rtk's. `claudeDefaultMode` and rtk's
          hook are set through this too.
        '';
      };
    };
    nixSandbox = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Run in-box Nix builds in Nix's build sandbox. The sandbox is built on
        user namespaces, so this also allows them for every guest user, and
        with them the "root in a namespace" foothold most kernel LPE chains
        start from. Off, builds run as plain nixbld users with the guest's
        filesystem and network in view: impure, but no more privileged than
        the agent, which can already run any code as itself.
      '';
    };
    kvm = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Let the agent use /dev/kvm inside the box, for hardware-accelerated
        VMs (NixOS VM tests, emulators) where the host allows nested
        virtualization. Off by default: the node is locked to root, keeping
        the guest kernel's virtualization paths out of the unprivileged
        agent's reach — the same kind of surface the user-namespace lockdown
        closes. The box itself always runs under the host's KVM regardless;
        this only governs VMs started inside it.
      '';
    };
    rtk = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Install rtk and register its Claude Code hook, which condenses Bash
          output (git, cargo, test runners, grep, ...) before it reaches the
          agent's context.
        '';
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.callPackage ../rtk-oss.nix {};
        defaultText = lib.literalMD "this nixpkgs' rtk, built without its BUSL-1.1 engine (`rtk-oss.nix`)";
        description = ''
          The rtk to install. The default is the Apache-2.0 edition, rtk-oss,
          which leaves out only the BUSL-1.1 compression engine cbox doesn't
          use. For the full edition, set it to `pkgs.rtk` and add "rtk" to
          `nixpkgs.config.allowUnfreePackages`.
        '';
      };
    };
    persist.project = {
      dir = lib.mkOption {
        # One path component, and not "." or "..".
        type = lib.types.strMatching "[.]?[A-Za-z0-9_-][A-Za-z0-9._-]*";
        default = ".cbox";
        description = ''
          Where in the shared directory the other `persist.project` options
          keep their state. It is created on first use, with a .gitignore
          that ignores everything in it.
        '';
      };
      sessions = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = ''
          Keep Claude Code's transcripts, project memory, todos, plans,
          /rewind checkpoints and prompt history in the shared directory, so
          the next box on it can `claude --continue` or `--resume`. The agent
          could already write anything there for the next box to read, so
          this adds no new way across; but transcripts hold whatever the
          agent saw, the session's environment included if it printed it.
        '';
      };
      shellHistory = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Keep bash history in the shared directory.";
      };
    };
    editor = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = null;
      example = lib.literalExpression "pkgs.helix";
      description = ''
        The editor to install and make the box's EDITOR and VISUAL, by its
        `meta.mainProgram`: what Claude Code opens a prompt in (Ctrl+G),
        and what git and the rest run. null leaves NixOS's default, nano.
      '';
    };
    display = lib.mkOption {
      type = lib.types.str;
      default = "1920x1080x24";
      description = "Xvfb screen geometry for DISPLAY=:99.";
    };
    memoryGuard = {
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
  };
}
