# cbox-guest, cbox's side in the box (crates/cbox-guest). Built with the
# image's nixpkgs, like everything else in it.
{
  lib,
  rustPlatform,
}: let
  # The repo's root, which the sources below are taken from.
  root = ../..;
in
  rustPlatform.buildRustPackage {
    pname = "cbox-guest";
    version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

    # Only what it builds from, so editing the host's crates doesn't rebuild
    # the image. The workspace's other members are missing from this source,
    # and cargo, which the hooks run with --offline, drops them from its copy
    # of Cargo.lock; their dependencies are vendored all the same.
    src = lib.fileset.toSource {
      inherit root;
      fileset = lib.fileset.unions [
        (root + "/Cargo.toml")
        (root + "/Cargo.lock")
        (root + "/crates/cbox-protocol")
        (root + "/crates/cbox-guest")
      ];
    };
    cargoLock.lockFile = root + "/Cargo.lock";
    cargoBuildFlags = ["-p" "cbox-guest"];
    cargoTestFlags = ["-p" "cbox-guest" "-p" "cbox-protocol"];

    meta = {
      description = "cbox's side in the box";
      mainProgram = "cbox-guest";
    };
  }
