# cbox.rust: Rust in the box, for projects that build with cargo.
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.cbox.rust;
  coreutils = "${pkgs.coreutils}/bin";
  days = cfg.targetRetentionDays;

  # What no session has started with for cbox.rust.targetRetentionDays: an
  # earlier rustc's, such as the image's before an update. $1 is targetDir,
  # $2 the directory the session starts with, which stays. Only directories
  # with a .cbox-used, which are ours. Renamed first, which is instant, and
  # then deleted in the background, since deleting gigabytes over virtiofs
  # isn't; a later session finishes whatever is left.
  cleanupScript = pkgs.writeShellScript "cbox-cargo-target-cleanup" ''
    set -eu
    root=$1 keep=$2
    for d in "$root"/*/; do
      d=''${d%/}
      [ "$d" != "$keep" ] && [ -f "$d/.cbox-used" ] || continue
      if [ -n "$(${pkgs.findutils}/bin/find "$d/.cbox-used" -mtime +${toString days})" ]; then
        ${coreutils}/mv -T "$d" "$root/.trash-''${d##*/}-$$" 2> /dev/null || true
      fi
    done
    set -- "$root"/.trash-*
    if [ -e "$1" ]; then
      ${pkgs.util-linux}/bin/setsid -f ${coreutils}/rm -rf -- "$@" < /dev/null > /dev/null 2>&1
    fi
  '';

  # Prints the target dir for the rustc on PATH, which is the devshell's when
  # the session started in one, or nothing when there is no rustc to build
  # with. One per rustc: cargo names what each rustc builds apart from what
  # any other builds anyway (`rustc -vV` goes into every hash), so nothing is
  # shared between them, and a directory per rustc is what cleanup goes by.
  targetScript = pkgs.writeShellScript "cbox-cargo-target" ''
    set -eu
    root=$1
    command -v rustc > /dev/null || exit 0
    info=$(rustc -vV) || exit 0 # a rustup proxy with no toolchain, say
    key=$(printf '%s\n' "$info" | ${coreutils}/sha256sum | ${coreutils}/cut -c1-16)
    if [ -e /run/cbox/shared ]; then
      # Another box had /work open when this one started, and nothing keeps
      # two cargos in different boxes apart. This box builds on its own disk.
      dir=$HOME/.cache/cbox/cargo-target/$key
      ${coreutils}/mkdir -p "$dir"
    else
      dir=$root/$key
      ${coreutils}/mkdir -p "$dir"
      [ -e "$root/.gitignore" ] || printf '*\n' > "$root/.gitignore"
      printf '%s\n' "$info" > "$dir/.cbox-rustc"
      ${coreutils}/touch "$dir/.cbox-used"
      # Only here, where no other box was on the directory when this one
      # started: an older box still running would be using one of the others.
      ${lib.optionalString (days != null) ''${cleanupScript} "$root" "$dir"''}
    fi
    printf '%s\n' "$dir"
  '';
in {
  options.cbox.rust = {
    enable = lib.mkEnableOption ''
      Rust in the box: a toolchain in the image (`packages`), and cargo
      builds in a target dir of the box's own (`targetDir`). Off, the image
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
    targetDir = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "/.*");
      default = "/work/${config.cbox.persist.project.dir}/target";
      defaultText = lib.literalExpression ''"/work/''${config.cbox.persist.project.dir}/target"'';
      description = ''
        Where cargo builds in a box: CARGO_TARGET_DIR is set to a directory
        in here named for the session's rustc (the devshell's, when there is
        one), unless the session's environment already sets it (`cbox --env
        CARGO_TARGET_DIR`, or the devshell). It takes precedence over a
        project's own `build.target-dir`, as the environment does in cargo.

        The project's own target/ stays the host's. A box and the host
        building there would each rebuild every dependency after the other
        had: cargo fingerprints a crates.io dependency by the absolute path
        of its source, which is under each side's own CARGO_HOME, while the
        files it writes are named the same on both sides. Nor does a lock
        reach between them.

        In a box that another box shared the directory with when it started,
        it is ~/.cache/cbox/cargo-target on the box's own disk instead, gone
        with the box. null leaves cargo's default, the project's target/.
      '';
    };
    targetRetentionDays = lib.mkOption {
      type = lib.types.nullOr lib.types.ints.positive;
      default = 30;
      description = ''
        Delete a rustc's directory in `targetDir` once no session has
        started with that rustc for this many days. That is what an image
        update leaves behind: a full set of builds for the rustc it
        replaced, which nothing uses again, since cargo never shares files
        between two rustcs. Kept this long in case you go back. A box only
        deletes when no other box had the directory open as it started, and
        never the directory of the rustc it is starting with. null keeps
        everything; deleting `targetDir` is always safe while no box is
        running on the project.

        A host shell pointed at one of these directories doesn't count as
        using it: after this many days without a session on that rustc, a
        box deletes it. Within one rustc's directory, crates that
        Cargo.lock no longer names and rustc's incremental caches pile up
        until `cargo clean`.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = cfg.packages;
    cbox.enterCommands = lib.mkIf (cfg.targetDir != null) ''
      # cbox.rust.targetDir (see rust.nix).
      if [ -z "''${CARGO_TARGET_DIR:-}" ]; then
        if cbox_target=$(${targetScript} ${lib.escapeShellArg cfg.targetDir}); then
          if [ -n "$cbox_target" ]; then export CARGO_TARGET_DIR=$cbox_target; fi
        else
          echo "cbox-enter: no target dir of the box's own; cargo builds in the project's" >&2
        fi
      fi
    '';
    cbox.extraNotes = lib.mkMerge [
      (lib.mkIf (cfg.packages != []) ''
        - A Rust toolchain from this box's nixpkgs is installed (cargo, rustc,
          clippy, rustfmt); no need to fetch one. A project's own devshell or
          rust-toolchain file may ask for another.
      '')
      (lib.mkIf (cfg.targetDir != null) ''
        - cargo builds in $CARGO_TARGET_DIR, not the project's target/, which
          is the host's: look for binaries in $CARGO_TARGET_DIR/debug. It is
          named for the rustc the session started with. Under ~/.cache it means
          another box had /work open when this one started; builds there are
          gone with this box.
      '')
    ];
  };
}
