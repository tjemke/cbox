# cbox.rtk: rtk in the box, with its Claude Code hook, which rewrites Bash
# commands to run through rtk so their output is condensed.
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.cbox.rtk;

  # rtk's own agent instructions for this rtk version, taken from what
  # `rtk init -g` would write, so they can't drift from the binary.
  rtkNotes = pkgs.runCommand "cbox-RTK.md" {} ''
    export HOME=$TMPDIR
    mkdir "$HOME/.claude"
    ${lib.getExe cfg.package} init -g --auto-patch > /dev/null
    cp "$HOME/.claude/RTK.md" "$out"
  '';
in {
  options.cbox.rtk = {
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
      defaultText = lib.literalMD "this nixpkgs' rtk, built without its BUSL-1.1 engine (`nix/rtk-oss.nix`)";
      description = ''
        The rtk to install. The default is the Apache-2.0 edition, rtk-oss,
        which leaves out only the BUSL-1.1 compression engine cbox doesn't
        use. For the full edition, set it to `pkgs.rtk` and add "rtk" to
        `nixpkgs.config.allowUnfreePackages`.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [cfg.package];

    # Same hook `rtk init -g` registers, by store path. It rewrites the
    # command (`git status` -> `rtk git status`) and returns no permission
    # decision, except "allow" where a permissions.allow rule already
    # allows the call. Auto mode reviews the command as the agent wrote it,
    # not the rewrite. When one response holds several rewritten Bash
    # calls, Claude Code refuses all but the first until the agent sends
    # them again (see "hook changed input after review" in its errors docs).
    cbox.claudeCode.settings.hooks.PreToolUse = [
      {
        matcher = "Bash";
        hooks = [
          {
            type = "command";
            command = "${lib.getExe cfg.package} hook claude";
          }
        ];
      }
    ];

    # Last in CLAUDE.md, after a blank line, as `rtk init -g` leaves it.
    cbox.extraNotes = lib.mkAfter "\n@RTK.md\n";
    systemd.tmpfiles.settings."10-cbox"."/home/agent/.claude/RTK.md"."L+".argument = "${rtkNotes}";
  };
}
