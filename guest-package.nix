# cbox-guest, cbox's side in the box (crates/cbox-guest). Built with the
# image's nixpkgs, like everything else in it.
{
  lib,
  rustPlatform,
}:
rustPlatform.buildRustPackage {
  pname = "cbox-guest";
  version = (lib.importTOML ./Cargo.toml).workspace.package.version;

  # Only what it builds from, so editing the host's crates doesn't rebuild
  # the image. The workspace's other members are missing from this source,
  # and cargo, which the hooks run with --offline, drops them from its copy
  # of Cargo.lock; their dependencies are vendored all the same.
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./crates/cbox-protocol
      ./crates/cbox-guest
    ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  cargoBuildFlags = ["-p" "cbox-guest"];
  cargoTestFlags = ["-p" "cbox-guest" "-p" "cbox-protocol" "--features" "cbox-protocol/persist-global"];

  meta = {
    description = "cbox's side in the box";
    mainProgram = "cbox-guest";
  };
}
