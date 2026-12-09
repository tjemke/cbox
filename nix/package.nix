{
  lib,
  rustPlatform,
  makeWrapper,
  bash,
  openssh,
  passt,
  socat,
  tigervnc,
  virtiofsd,
  runCommand,
  guest,
  guestNixpkgsDate ? null,
  # Top-level keys of the guest's ~/.claude/settings.json (`settings`) and
  # ~/.claude.json (`claudeJson`) to carry from one box to every later one, as
  # programs.cbox.persist.global describes. Any at all builds the
  # `persist-global` feature.
  persistGlobal ? {},
}: let
  # microvm.nix writes the VM's size into the run script as literals. A copy of
  # the runner with those literals turned into variables lets `cbox --cpus N
  # --mem SIZE` resize a box without building anything: the image is the same
  # whatever the size, and this way so is the runner. Unset, the variables fall
  # back to microvm.vcpu and microvm.mem, so those stay the defaults.
  #
  # The shared-memory backend virtiofs needs has to be exactly as big as -m,
  # so both take the same variable. --replace-fail turns a microvm.nix that writes
  # these differently into a build failure instead of a box stuck at one size.
  inherit (guest.config.microvm) mem vcpu;
  runner = runCommand "cbox-runner" {} ''
    cp -r ${guest.config.microvm.declaredRunner} $out
    chmod -R u+w $out
    # The scripts in bin/ are symlinks into their own store paths.
    run=$(readlink -f $out/bin/microvm-run)
    rm $out/bin/microvm-run
    cp $run $out/bin/microvm-run
    chmod u+w $out/bin/microvm-run
    substituteInPlace $out/bin/microvm-run \
      --replace-fail ' -m ${toString mem}M -smp ${toString vcpu} ' \
                     ' -m "''${CBOX_RUNNER_MEM_MIB:-${toString mem}}M" -smp "''${CBOX_RUNNER_VCPUS:-${toString vcpu}}" ' \
      --replace-fail "'memory-backend-memfd,id=mem,size=${toString mem}M,share=on'" \
                     '"memory-backend-memfd,id=mem,size=''${CBOX_RUNNER_MEM_MIB:-${toString mem}}M,share=on"'
  '';

  # Keys whose value is a command Claude Code runs, even as a plain string.
  # Kept across, one box could plant one for every box after it.
  commandKeys = ["apiKeyHelper" "awsAuthRefresh" "awsCredentialExport" "otelHeadersHelper"];
  checkKey = key:
    lib.throwIf (builtins.match "[A-Za-z0-9_.-]+" key == null)
    "cbox: persist.global: not a key name: ${builtins.toJSON key}"
    (lib.throwIf (lib.elem key commandKeys)
      "cbox: persist.global: ${key} holds a command; carried across, one box could set it for every later one"
      key);
  globalKeys = {
    CBOX_PERSIST_GLOBAL_SETTINGS = map checkKey (persistGlobal.settings or []);
    CBOX_PERSIST_GLOBAL_CLAUDE_JSON = map checkKey (persistGlobal.claudeJson or []);
  };
  persistingGlobal = lib.any (keys: keys != []) (lib.attrValues globalKeys);
  globalFlags = lib.concatLists (lib.mapAttrsToList (var: keys:
    lib.optionals (keys != []) ["--set" var (lib.concatStringsSep "," keys)])
  globalKeys);
  # The repo's root, which the sources below are taken from.
  root = ../.;
in
  rustPlatform.buildRustPackage {
    pname = "cbox";
    version = (lib.importTOML (root + "/Cargo.toml")).workspace.package.version;

    # Only the host's Rust sources, so editing the guest or cbox-guest doesn't
    # rebuild the binary. cargo drops the missing member from its copy of
    # Cargo.lock, as in guest/package.nix.
    src = lib.fileset.toSource {
      inherit root;
      fileset = lib.fileset.unions [
        (root + "/Cargo.toml")
        (root + "/Cargo.lock")
        (lib.fileset.difference (root + "/crates") (root + "/crates/cbox-guest"))
      ];
    };
    cargoLock.lockFile = root + "/Cargo.lock";
    # Only what the binary links: cbox-persist-global is built and tested with
    # the feature that pulls it in, and not at all without it.
    buildFeatures = lib.optional persistingGlobal "cbox/persist-global";
    cargoBuildFlags = ["-p" "cbox"];
    cargoTestFlags = ["-p" "cbox" "-p" "cbox-protocol"] ++ lib.optionals persistingGlobal ["-p" "cbox-persist-global"];

    nativeBuildInputs = [makeWrapper];
    nativeCheckInputs = [bash]; # the quoting test round-trips through `sh`

    # cbox shells out to all of these; the wrapper is what writeShellApplication's
    # runtimeInputs used to do. Everything coreutils provided (tail, od, tr, cut,
    # realpath, timeout, ...) the binary now does itself.
    postInstall = ''
      wrapProgram $out/bin/cbox \
        --set CBOX_RUNNER ${lib.escapeShellArg runner} \
        ${lib.optionalString (guestNixpkgsDate != null) "--set CBOX_GUEST_NIXPKGS_DATE ${guestNixpkgsDate}"} \
        ${lib.escapeShellArgs globalFlags} \
        --prefix PATH : ${lib.makeBinPath [openssh passt socat tigervnc virtiofsd]}
    '';

    passthru = {inherit guest runner;};
    meta = {
      description = "Ephemeral NixOS microVMs for coding agents, with a headed browser";
      mainProgram = "cbox";
      platforms = lib.platforms.linux;
    };
  }
