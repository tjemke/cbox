# cbox.python: Python tooling in the box, ruff to format and ty, through uv,
# to typecheck.
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.cbox.python;
in {
  options.cbox.python = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Python tooling in the box: ruff and uv in the image (`packages`),
        and a note in the agent's ~/.claude/CLAUDE.md that the Python it
        writes, scripts included, has type annotations (checked with ruff's
        ANN rules), is formatted with `ruff format` and typechecks under
        `uvx ty check`. Off, neither is installed and the agent isn't told
        any of this. python3 itself is in the image either way: Claude Code
        uses it for scripts of its own in any project.

        ty comes from PyPI through uv rather than from nixpkgs, which lags
        far behind it: the first `uvx ty` in a box downloads the newest
        release, and the box's later sessions reuse it. That is the same ty
        Astral's Claude Code plugin runs as its language server
        (`uvx ty@latest server`), so the agent's checks and the editor's
        diagnostics agree. Without PyPI, there is no ty.
      '';
    };
    packages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = with pkgs; [ruff uv];
      defaultText = lib.literalExpression "with pkgs; [ruff uv]";
      description = ''
        What to install, from the image's nixpkgs unless you say otherwise.
        The note names ruff and uv whatever this holds, so a list without
        them leaves the agent to find its own, from nixpkgs or the project's
        devshell.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = cfg.packages;
    cbox.extraNotes = ''
      - Python you write, scripts included, has type annotations: every
        function's parameters and return type, and variables where the type
        isn't obvious; `ruff check --select ANN` lists what is missing. Format
        it with `ruff format` and typecheck it with `uvx ty check` (`uv run
        ty check` where the project pins ty), and fix what they report before
        calling the work done. Both read the project's own configuration
        (pyproject.toml, ruff.toml, ty.toml); a project that formats or
        typechecks with other tools keeps using those.
    '';
  };
}
