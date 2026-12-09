# cbox.persist.project: per-project state in the shared directory, under
# /work/<dir>, carried over to the next box on it. cbox-setup sets it up
# (crates/cbox-guest/src/persist_project.rs).
{
  config,
  lib,
  ...
}: let
  cfg = config.cbox.persist.project;
  dir = "/work/${cfg.dir}";
in {
  options.cbox.persist.project = {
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

  config = lib.mkMerge [
    (lib.mkIf (cfg.sessions || cfg.shellHistory) {
      cbox.setup.extraArgs = ["--persist-project" (lib.escapeShellArg dir)];

      # One bullet, wrapped like the rest of CLAUDE.md.
      cbox.extraNotes = lib.mkBefore (
        lib.concatStringsSep "\n  " (
          [
            "- ${dir} carries state over to the next box on this directory,"
            "and ignores itself in git."
          ]
          ++ lib.optionals cfg.sessions [
            "Claude Code's sessions are kept there: `claude --continue` and"
            "`--resume` find earlier boxes' transcripts, and project memory"
            "carries over."
          ]
          ++ lib.optional cfg.shellHistory "Bash history is kept there."
        )
        + "\n"
      );
    })

    (lib.mkIf cfg.sessions {
      cbox.setup.extraArgs = ["--sessions"];
    })

    (lib.mkIf cfg.shellHistory {
      environment.variables = {
        HISTFILE = "${dir}/bash_history";
        HISTFILESIZE = "100000";
        HISTSIZE = "100000";
      };
      # Several shells (cbox attach) append rather than overwrite each other.
      programs.bash.interactiveShellInit = "shopt -s histappend";
    })
  ];
}
