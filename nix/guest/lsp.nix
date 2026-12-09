# cbox.lsp: what `cbox --lsp` installs Claude Code's LSP plugins from. The
# per-session part, whether to, and the plugins for the servers on the
# session's PATH, is cbox-enter's (crates/cbox-guest/src/lsp.rs).
{
  config,
  lib,
  ...
}: let
  cfg = config.cbox.lsp;
in {
  options.cbox.lsp = {
    marketplaces = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "anthropics/claude-plugins-official"
        "astral-sh/claude-code-plugins"
      ];
      example = ["anthropics/claude-plugins-official" "Piebald-AI/claude-code-lsps"];
      description = ''
        Plugin marketplaces, as `claude plugin marketplace add` takes them
        (`owner/repo` for GitHub, a URL, or a path). With `cbox --lsp`, a
        box's first session adds them, and every session installs the plugins
        in them that start a language server it has on PATH. Anthropic's
        covers rust-analyzer, gopls, pyright, typescript-language-server,
        clangd and others; Astral's starts ty through uvx, which cbox.python
        installs, and brings skills for uv, ruff and ty. A marketplace's
        plugins run in the box as the agent, with its token, so only list
        ones you trust; an empty list makes `--lsp` do nothing.
      '';
    };
    waitSeconds = lib.mkOption {
      type = lib.types.ints.positive;
      default = 20;
      description = ''
        How long a session waits at least for the marketplaces to download,
        counted from when it starts entering; while the devshell builds, it
        waits that long as well. Past that, it starts without the plugins,
        and the download carries on for the box's later sessions. Only a
        box's first session downloads anything, about 6 s on a good
        connection.
      '';
    };
  };

  config.cbox.enter.lsp = lib.mkIf (cfg.marketplaces != []) {
    claude = lib.getExe config.cbox.claudeCode.package;
    inherit (cfg) marketplaces waitSeconds;
  };
}
