# cbox.rust: Rust in the box, for projects that build with cargo.
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.cbox.rust;
in {
  options.cbox.rust = {
    enable = lib.mkEnableOption ''
      Rust in the box: a toolchain in the image (`packages`). Off, the image
      has none of it
    '';
    packages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = with pkgs; [cargo rustc clippy rustfmt stdenv.cc];
      defaultText = lib.literalExpression "with pkgs; [cargo rustc clippy rustfmt stdenv.cc]";
      description = ''
        The toolchain to install, from the image's nixpkgs unless you say
        otherwise. In the image, it needs no download in each new box, where
        `nix shell nixpkgs#cargo ...` fetches several hundred MiB into an
        empty store; the image grows by about that much instead. `stdenv.cc`
        is the linker cargo calls. A project whose devshell brings its own
        toolchain needs none of these; an empty list leaves them out.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = cfg.packages;
    cbox.extraNotes = lib.mkIf (cfg.packages != []) ''
      - A Rust toolchain from this box's nixpkgs is installed (cargo, rustc,
        clippy, rustfmt); no need to fetch one. A project's own devshell or
        rust-toolchain file may ask for another.
    '';
  };
}
