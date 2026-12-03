# The box itself. Everything a session varies (project dir, keys, env, git
# mode, LAN policy, vsock CID) arrives at runtime from cbox; nothing here
# depends on it, so the store image is built once and reused.
{
  config,
  lib,
  pkgs,
  ...
}: let
  cfg = config.cbox;

  # QEMU fw_cfg entries written by cbox (see microvm.extraArgsScript below).
  fwcfg = "/sys/firmware/qemu_fw_cfg/by_name/opt/cbox";

  # Every way in (`cbox`, `cbox attach`) runs this over ssh.
  #
  # With cbox.memoryGuard, the session runs in a scope of its own under the
  # agent's systemd user manager rather than in the ssh login's session scope,
  # which root owns. Two things follow from where it lands:
  #
  # - Its parent, app.slice, belongs to the agent, so Claude Code can create
  #   its tool memory cgroup (claude-code-bash) next to the scope and move
  #   Bash tool commands into it. Without a writable parent it silently runs
  #   them uncapped. CLAUDE_CODE_TOOL_MEMORY_LIMIT is what switches that on.
  # - OOMPolicy=continue: systemd's default for a scope is `stop`, which ends
  #   every process in it, the harness included, as soon as the kernel
  #   OOM-kills any one of them.
  #
  # Fails open: if the user manager can't take the scope, the session starts
  # as it always did, with a warning.
  #
  # With `cbox --devshell=auto` or `always` the session starts in /work's
  # devshell, as cbox-devshell below leaves it. `auto` fails open: a project
  # with no devshell, or one that doesn't build, gets a plain shell (to fix
  # it from, in the second case). `always` fails closed: no devshell, no
  # session. Programs are named by path from there on, since the devshell's
  # PATH comes first.
  cbox-enter = pkgs.writeShellScriptBin "cbox-enter" ''
    set -eu
    if [ -r /run/cbox/env ]; then
      . /run/cbox/env
    fi
    cd /work
    if [ -d /run/cbox/devshell ]; then
      devshell=$(cat /run/cbox/devshell-mode)
      if ${cbox-devshell} /run/cbox/devshell /work; then
        if [ -e /run/cbox/devshell/env.sh ]; then
          # The project's script, shellHook and all, so not under -eu. It sets
          # SHELL to stdenv's bash, which has no readline; the session's shell
          # stays the login one.
          cbox_shell=''${SHELL-}
          set +eu
          . /run/cbox/devshell/env.sh
          set -eu
          if [ -n "$cbox_shell" ]; then export SHELL=$cbox_shell; else unset SHELL; fi
        elif [ "$devshell" = always ]; then
          echo "cbox-enter: /work has no devShells.${pkgs.stdenv.hostPlatform.system}.default or shell.nix," >&2
          echo "            and --devshell=always needs one" >&2
          exit 1
        fi
      elif [ "$devshell" = always ]; then
        echo "cbox-enter: could not set up the devshell, and --devshell=always needs it;" >&2
        echo "            start with --devshell=auto for a shell to fix it from" >&2
        exit 1
      else
        echo "cbox-enter: could not set up the devshell; starting without it" >&2
      fi
    fi
    ${cfg.enterCommands}
    wrap=()
    ${lib.optionalString cfg.memoryGuard.enable ''
      # Claude Code's own default for this cap, total - max(2 GiB, 15%),
      # which it only applies when a flag on its servers says so; setting the
      # variable turns the cap on regardless. Worked out here rather than in
      # the image because `cbox --mem` sizes each box when it starts. A value
      # passed in with `cbox --env CLAUDE_CODE_TOOL_MEMORY_LIMIT` wins; "none"
      # turns the cap off.
      if [ -z "''${CLAUDE_CODE_TOOL_MEMORY_LIMIT:-}" ]; then
        total=$(( $(${pkgs.gawk}/bin/awk '/^MemTotal:/ { print $2 }' /proc/meminfo) * 1024 ))
        reserve=$(( total * 15 / 100 ))
        [ "$reserve" -ge $(( 2 << 30 )) ] || reserve=$(( 2 << 30 ))
        # Below 1 GiB a cap kills more than it saves; leave it off.
        if [ $(( total - reserve )) -ge $(( 1 << 30 )) ]; then
          export CLAUDE_CODE_TOOL_MEMORY_LIMIT=$(( total - reserve ))
        fi
      fi
      # --expand-environment=no: systemd-run otherwise expands $VAR in the
      # command's arguments the way a unit file would, so a `$HOME` meant for
      # the shell would arrive already expanded.
      scope=(${config.systemd.package}/bin/systemd-run --user --scope --quiet --collect
        --expand-environment=no --description="cbox session"
        -p OOMPolicy=continue -p MemoryAccounting=yes --)
      if "''${scope[@]}" true 2> /dev/null; then
        wrap=("''${scope[@]}")
      else
        echo "cbox-enter: no scope from the systemd user manager; starting without" >&2
        echo "            one, so a command that runs out of memory can take the" >&2
        echo "            session down with it" >&2
      fi
    ''}
    bash=${lib.getExe pkgs.bashInteractive}
    if [ "$#" -eq 0 ]; then
      exec "''${wrap[@]}" "$bash" -l
    fi
    exec "''${wrap[@]}" "$bash" -lc 'exec "$@"' cbox-enter "$@"
  '';

  # `cbox --devshell`: the project's devshell, as `nix print-dev-env` writes
  # it, worked out by the first session into the box for every session after
  # it. Every box starts with an empty store, so each box builds it again.
  # Runs as the agent: it evaluates and builds what /work says, which the
  # agent can write anyway, and nothing of it runs on the host.
  #
  # $1 is the directory cbox-setup made for it, $2 the project. Leaves
  # env.sh there when the project has a devshell and `none` when it has none.
  # On failure it leaves neither, so the next session tries again.
  cbox-devshell = let
    nix = "${config.nix.package}/bin/nix";
    flock = "${pkgs.util-linux}/bin/flock";
    system = pkgs.stdenv.hostPlatform.system;
  in
    pkgs.writeShellScript "cbox-devshell" ''
      set -eu
      d=$1 dir=$2

      # One session works it out; one that starts meanwhile waits for it.
      exec 9> "$d/lock"
      if ! ${flock} -n 9; then
        echo "cbox: waiting for another session to set up the devshell" >&2
        ${flock} 9
      fi
      if [ -e "$d/env.sh" ] || [ -e "$d/none" ]; then
        exit 0
      fi

      # What `nix develop` would take, without its fallback to the default
      # package: entering that can mean building the whole project first.
      # The flake is spelled out because builtins.getFlake reads a bare path
      # as path:, which copies untracked files too, where the CLI takes a git
      # checkout as git+file. stdin is /dev/null so Nix asks nothing, such as
      # whether to take a flake's nixConfig; the agent isn't a trusted user,
      # so the daemon would ignore it anyway.
      args=()
      if [ -e "$dir/flake.nix" ]; then
        if [ -e "$dir/.git" ]; then flake=git+file://$dir; else flake=path:$dir; fi
        has=$(CBOX_FLAKE=$flake ${nix} eval --impure --raw --expr '
          let s = (builtins.getFlake (builtins.getEnv "CBOX_FLAKE")).devShells or {};
          in if s ? "${system}" && s."${system}" ? default then "1" else "0"
        ' < /dev/null)
        if [ "$has" = 1 ]; then
          args=(--no-write-lock-file "$flake#devShells.${system}.default")
        fi
      fi
      if [ "''${#args[@]}" -eq 0 ] && [ -e "$dir/shell.nix" ]; then
        args=(--file "$dir/shell.nix")
      fi
      if [ "''${#args[@]}" -eq 0 ]; then
        touch "$d/none" # cbox-enter says so if the mode asks for one
        exit 0
      fi

      echo "cbox: entering the devshell of $dir" >&2
      # --profile is a GC root: a nix-collect-garbage in the box can't take
      # the devshell away from the sessions using it.
      ${nix} print-dev-env --profile "$d/profile" "''${args[@]}" < /dev/null > "$d/env.sh.new"
      mv "$d/env.sh.new" "$d/env.sh"
    '';

  # ~/.claude/CLAUDE.md: what's always true of a box, then what depends on
  # its options.
  baseNotes = ''
    # You are inside a cbox

    This is a disposable NixOS microVM. It is destroyed when the session ends;
    only /work (the project directory shared from the host) survives.

    - No root, no sudo. Get tools with `nix shell nixpkgs#<pkg>` or the
      project's `nix develop`. `nixpkgs` is the tree this box was built from,
      already on disk; `nixpkgs/nixpkgs-unstable#<pkg>` fetches the newest.
      Prebuilt Linux binaries (npm/pip downloads) run via nix-ld.
    - If `$IN_NIX_SHELL` is set, your session started in the project's
      devshell, as it was when the box's first session began. After editing
      what defines it, run commands through `nix develop -c` (or
      `nix-shell --run` for a shell.nix) to get the new one.
    - A virtual display runs at DISPLAY=:99 (1920x1080). Headed browsers and
      Electron apps work there. Browsers on PATH: `chromium`,
      `google-chrome-stable`. The human may be watching over VNC.
    - Network: public internet only. The host and private/LAN addresses are
      unreachable unless the session was started with --lan.
    - Git: if /work/.git is read-only you cannot commit. Leave your changes in
      the working tree for the human to review and commit. If you are asked to
      commit anyway, write /work/commit-plan.sh for the human to run on the
      host, splitting and wording the commits as the repo's AGENTS.md or
      similar asks. If an older plan is there and its commits aren't in
      `git log` yet, ask before replacing it. The script pins the base commit
      and carries each commit's patch and message inline, in quoted heredocs.
      It replays them all on a scratch index (GIT_INDEX_FILE) and commits
      nothing unless that matches the working tree, then runs
      `git apply --cached` and `git commit -F` for each: index and HEAD only,
      never the working tree. Test it on a `git clone /work` first. The human
      runs it on their host, so keep it plain enough to read.
  '';
  graphicsNotes = ''
    - OpenGL, EGL and Vulkan work on the display, rendered on the CPU by
      Mesa (llvmpipe, lavapipe). There is no GPU, so heavy 3D is slow.
      Chrome blocklists llvmpipe: pass `--ignore-gpu-blocklist` for WebGL.
  '';
  kvmNotes = ''
    - /dev/kvm is available: you can run hardware-accelerated VMs (NixOS VM
      tests, emulators) where the host allows nested virtualization.
  '';
  sandboxNotes = ''
    - Nix builds here are not sandboxed: they can see the whole filesystem
      and the network. A derivation that builds here may still be impure;
      say so rather than claiming it is reproducible.
  '';
  memoryNotes = ''
    - Memory is capped and there is no swap. Your Bash commands share one
      cap a little below the box's RAM (CLAUDE_CODE_TOOL_MEMORY_LIMIT, in
      bytes). A command killed by SIGKILL, or reported as killed at the tool
      memory limit, ran into it. Don't just run it again: build with less
      parallelism (`cargo build -j1`, `make -j1`, fewer test threads), build
      fewer targets at once, or tell the human the box needs more memory
      (`cbox --mem`). Big Rust crates can need many GiB for a single rustc.
  '';
  # cbox.persist.project: per-project state in the shared directory, under
  # /work/<dir>. Paths are relative to ~/.claude, mirrored there.
  persistedClaude = lib.optionals cfg.persist.project.sessions [
    "projects/-work" # transcripts, and the project's auto-memory
    "file-history" # checkpoints behind /rewind
    "todos"
    "plans"
  ];
  persistingProject = cfg.persist.project.sessions || cfg.persist.project.shellHistory;
  persistProjectDir = "/work/${cfg.persist.project.dir}";

  # Runs as the agent, never as root: everything under /work is the agent's
  # to plant symlinks in, and root following one would write wherever it
  # pointed.
  persistProjectSetup = pkgs.writeShellScript "cbox-persist-project" ''
    set -eu
    d=${persistProjectDir}
    c=/home/agent/.claude
    mkdir -p "$d"
    # Transcripts and history can hold anything the agent saw; keep them
    # out of commits without touching the project's own .gitignore.
    [ -e "$d/.gitignore" ] || printf '*\n' > "$d/.gitignore"
    ${lib.concatMapStrings (p: ''
        mkdir -p "$d/claude/${p}" "$(dirname "$c/${p}")"
        ln -sfn "$d/claude/${p}" "$c/${p}"
      '')
      persistedClaude}
    ${lib.optionalString cfg.persist.project.sessions ''
      # The up-arrow history. One file shared by every project on a normal
      # install; every box sees only /work, so it is per project here.
      touch "$d/claude/history.jsonl"
      ln -sfn "$d/claude/history.jsonl" "$c/history.jsonl"
    ''}
  '';

  # Settings kept from earlier boxes (programs.cbox.persist.global), merged
  # over the seeded ones. The host only hands over listed keys with scalar
  # values, keyed by file, so a shallow merge is all this needs. As the agent,
  # for the same reason as cbox-persist-project: its home is its own.
  persistGlobalSetup = pkgs.writeShellScript "cbox-persist-global" ''
    set -eu
    # Read from stdin, not /dev/stdin: the pipe is root's, and reopening
    # it by path is refused once runuser has dropped to the agent.
    kept=$(cat)
    for f in .claude/settings.json .claude.json; do
      p=/home/agent/$f
      [ -e "$p" ] || printf '{}\n' > "$p"
      ${lib.getExe pkgs.jaq} --arg f "$f" --argjson r "$kept" \
        '. + ($r[$f] // {})' "$p" > "$p.new"
      mv "$p.new" "$p"
    done
  '';

  # One bullet, wrapped like the rest of CLAUDE.md.
  persistNotes =
    lib.concatStringsSep "\n  " (
      [
        "- ${persistProjectDir} carries state over to the next box on this directory,"
        "and ignores itself in git."
      ]
      ++ lib.optionals cfg.persist.project.sessions [
        "Claude Code's sessions are kept there: `claude --continue` and"
        "`--resume` find earlier boxes' transcripts, and project memory"
        "carries over."
      ]
      ++ lib.optional cfg.persist.project.shellHistory "Bash history is kept there."
    )
    + "\n";
  agentNotes = pkgs.writeText "cbox-CLAUDE.md" (
    baseNotes
    + lib.optionalString persistingProject persistNotes
    + lib.optionalString config.hardware.graphics.enable graphicsNotes
    + lib.optionalString cfg.kvm kvmNotes
    + lib.optionalString (!cfg.nixSandbox) sandboxNotes
    + lib.optionalString cfg.memoryGuard.enable memoryNotes
    + cfg.extraNotes
    + lib.optionalString cfg.rtk.enable "\n@RTK.md\n"
  );

  # rtk's own agent instructions for this rtk version, taken from what
  # `rtk init -g` would write, so they can't drift from the binary.
  rtkNotes = pkgs.runCommand "cbox-RTK.md" {} ''
    export HOME=$TMPDIR
    mkdir "$HOME/.claude"
    ${lib.getExe cfg.rtk.package} init -g --auto-patch > /dev/null
    cp "$HOME/.claude/RTK.md" "$out"
  '';
in {
  # Each optional part of the box with more than a few lines to it, in a file
  # of its own, so what it adds is all in one place.
  imports = [./rust.nix];

  options.cbox = {
    enterCommands = lib.mkOption {
      type = lib.types.lines;
      default = "";
      internal = true;
      description = ''
        Shell run by cbox-enter, as the agent, at the start of every session
        once the devshell (if any) is entered, from the modules in `imports`.
        It runs under `set -eu` and must fail open: a session should start
        whatever goes wrong here.
      '';
    };
    extraNotes = lib.mkOption {
      type = lib.types.lines;
      default = "";
      internal = true;
      description = ''
        Bullets for the agent's ~/.claude/CLAUDE.md, from the modules in
        `imports`, after the ones about the box itself.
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
        default = pkgs.callPackage ./rtk-oss.nix {};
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

  config = {
    cbox.claudeCode.settings = lib.mkMerge [
      (lib.mkIf (cfg.claudeDefaultMode != null) {
        permissions.defaultMode = cfg.claudeDefaultMode;
      })
      (lib.mkIf cfg.rtk.enable {
        # Same hook `rtk init -g` registers, by store path. It rewrites the
        # command (`git status` -> `rtk git status`) and returns no permission
        # decision, except "allow" where a permissions.allow rule already
        # allows the call. Auto mode reviews the command as the agent wrote it,
        # not the rewrite. When one response holds several rewritten Bash
        # calls, Claude Code refuses all but the first until the agent sends
        # them again (see "hook changed input after review" in its errors docs).
        hooks.PreToolUse = [
          {
            matcher = "Bash";
            hooks = [
              {
                type = "command";
                command = "${lib.getExe cfg.rtk.package} hook claude";
              }
            ];
          }
        ];
      })
    ];

    system.stateVersion = lib.trivial.release; # nothing persists, so no migration concerns
    networking.hostName = "cbox";
    # A list rather than allowUnfreePredicate: lists from several modules add
    # up, so a guest module can allow one more without replacing these.
    nixpkgs.config.allowUnfreePackages = [
      "claude-code"
      "google-chrome"
    ];

    microvm = {
      hypervisor = "qemu"; # only runner here with fw_cfg (per-session secrets)
      vcpu = lib.mkDefault 4;
      mem = lib.mkDefault 8192;

      # The VM gets an erofs image of its own closure (storeOnDisk, the default
      # without a /nix/store share), not a view of the host store.
      writableStoreOverlay = "/nix/.rw-store";

      # Relative paths resolve against cbox's per-session directory, where
      # `disk` is a symlink into ~/.cache/cbox/<id>. Sparse; deleted on exit.
      volumes = [
        {
          image = "disk/store.img";
          label = "cbox-store";
          mountPoint = "/nix/.rw-store";
          size = 65536;
          mkfsExtraArgs = ["-q" "-m" "0" "-E" "lazy_itable_init=1,lazy_journal_init=1"];
        }
        {
          image = "disk/home.img";
          label = "cbox-home";
          mountPoint = "/home";
          size = 32768;
          mkfsExtraArgs = ["-q" "-m" "0" "-E" "lazy_itable_init=1,lazy_journal_init=1"];
        }
      ];

      # cbox runs its own unprivileged virtiofsd on this relative socket;
      # `source` is only used by microvm.nix's root virtiofsd launcher, which
      # cbox doesn't use.
      shares = [
        {
          proto = "virtiofs";
          tag = "work";
          source = "/var/empty";
          mountPoint = "/work";
          socket = "work.sock";
        }
      ];

      # passt (started by cbox) instead of QEMU's SLIRP, which maps
      # 10.0.2.2 to the host's loopback services.
      qemu.extraArgs = [
        "-netdev"
        "stream,id=net0,server=off,addr.type=unix,addr.path=passt.sock"
        "-device"
        "virtio-net-pci,netdev=net0,mac=02:c0:de:00:00:01,romfile="
      ];

      # Per-session hypervisor args: the vsock CID and one fw_cfg entry per
      # file in cred/. Files, not strings, so nothing secret lands in argv.
      extraArgsScript = "${pkgs.writeShellScript "cbox-runtime-args" ''
        read -r vsock_cid < cid
        args="-device vhost-vsock-pci,guest-cid=$vsock_cid"
        for f in cred/*; do
          args="$args -fw_cfg name=opt/cbox/''${f##*/},file=$f"
        done
        printf '%s\n' "$args"
      ''}";

      # We bind sshd to vsock ourselves; stop systemd-ssh-generator from
      # adding a second vsock::22 listener.
      kernelParams = ["systemd.ssh_auto=no"];
    };

    fileSystems."/home".neededForBoot = true; # user activation creates ~agent before systemd mounts
    boot.kernelModules = ["qemu_fw_cfg" "vmw_vsock_virtio_transport"];

    users = {
      mutableUsers = false;
      allowNoPasswordLogin = true; # deliberate: no root, no wheel, key-only agent login
      users.root.hashedPassword = "!";
      users.agent = {
        isNormalUser = true;
        uid = 1000; # cbox's virtiofsd shows host-owned files as 1000:100
        group = "users";
      };
    };
    security.sudo.enable = false;
    # The agent has no root/wheel, but unprivileged user namespaces are a
    # default-on Linux feature independent of that: any uid can CLONE_NEWUSER
    # into a namespace where it's "root" with a full capability set, which is
    # the precondition nearly every recent kernel LPE/sandbox-escape chain
    # needs (e.g. it's enough to mount overlayfs unprivileged, CVE-2023-0386's
    # vector). This sets user.max_user_namespaces = 0, which binds root too,
    # so nix-daemon's build sandbox (one user namespace per build) goes with
    # it; the two are one decision, made by cbox.nixSandbox.
    security.allowUserNamespaces = cfg.nixSandbox;
    nix.settings.sandbox = cfg.nixSandbox;

    # cbox.memoryGuard's backstop, for whatever Claude Code's tool cgroup
    # doesn't hold: another harness, MCP servers, a shell from `cbox attach`,
    # and in-box Nix builds, which nix-daemon runs in its own cgroup. Each
    # cap leaves the rest of the box to the kernel and sshd. Within a cap
    # the kernel kills the biggest process, which is the build far more often
    # than the harness. OOMPolicy=continue keeps nix-daemon up when one of its
    # builders goes; the build fails and says so. The user manager,
    # user@.service, already has OOMPolicy=continue from systemd itself.
    systemd.slices.user.sliceConfig = lib.mkIf cfg.memoryGuard.enable {
      MemoryMax = cfg.memoryGuard.sessionMax;
    };
    systemd.services.nix-daemon.serviceConfig = lib.mkIf cfg.memoryGuard.enable {
      MemoryMax = cfg.memoryGuard.sessionMax;
      OOMPolicy = "continue";
    };

    # These char devices front the host<->hypervisor and in-guest
    # virtualization paths; nothing the guest runs needs them (sshd uses the
    # AF_VSOCK socket API, not /dev/vsock, and the vhost/kvm nodes only matter
    # for running VMs *inside* the box). Left at systemd's defaults they are
    # world-accessible, which would put the guest kernel's virtualization code
    # within reach of the unprivileged agent — extra attack surface of the same
    # kind the user-namespace lockdown closes. So lock them to root.
    #
    # vhost-vsock/vhost-net have no live device at boot — their modules load on
    # first open — so the node sitting there at boot is the *static* node
    # created from systemd's default rule, which is world-writable. A rule
    # without OPTIONS+="static_node=..." only matches a later real uevent, so
    # that option is what makes these apply to the static node and not leave a
    # window open before the module ever loads.
    services.udev.extraRules = ''
      KERNEL=="vsock", OWNER="root", GROUP="root", MODE="0600"
      KERNEL=="vhost-vsock", OWNER="root", GROUP="root", MODE="0600", OPTIONS+="static_node=vhost-vsock"
      KERNEL=="vhost-net", OWNER="root", GROUP="root", MODE="0600", OPTIONS+="static_node=vhost-net"
      ${
        if cfg.kvm
        then ''KERNEL=="kvm", OWNER="root", GROUP="users", MODE="0660", OPTIONS+="static_node=kvm"''
        else ''KERNEL=="kvm", OWNER="root", GROUP="root", MODE="0600", OPTIONS+="static_node=kvm"''
      }
    '';

    services.openssh = {
      enable = true;
      startWhenNeeded = true;
      hostKeys = [];
      authorizedKeysInHomedir = false;
      authorizedKeysFiles = ["/run/cbox/authorized_keys"];
      settings = {
        AllowUsers = ["agent"];
        KbdInteractiveAuthentication = false;
        PasswordAuthentication = false;
        PermitRootLogin = "no";
      };
      extraConfig = "HostKey /run/cbox/ssh_host_ed25519_key";
    };
    systemd.sockets.sshd.socketConfig.ListenStream = lib.mkForce "vsock::22";

    networking = {
      useNetworkd = true;
      useDHCP = false;
      enableIPv6 = false;
      nameservers = ["169.254.1.1"]; # passt --dns-forward target
      firewall.enable = true;
      nftables = {
        enable = true;
        # Defence in depth only: passt has no destination filter, so LAN
        # blocking lives in the guest. The agent has no root to undo it.
        # cbox-setup deletes this table for `cbox --lan`.
        tables.cbox-egress = {
          family = "inet";
          content = ''
            chain output {
              type filter hook output priority filter; policy accept;
              oifname "lo" accept
              ip daddr 169.254.1.1 meta l4proto { tcp, udp } th dport { 53, 853 } accept
              udp dport 67 accept
              ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/4, 240.0.0.0/4 } reject
              meta nfproto ipv6 reject
            }
          '';
        };
      };
    };
    systemd.network = {
      wait-online.enable = false;
      networks."10-uplink" = {
        matchConfig.Type = "ether";
        networkConfig.DHCP = "ipv4";
        dhcpV4Config.UseDNS = false;
      };
    };

    nix.settings.experimental-features = ["nix-command" "flakes"];
    # No channels in a box; they'd only leave dead entries in NIX_PATH next to
    # the nixpkgs=flake:nixpkgs one nixpkgs.flake.source adds.
    nix.channel.enable = false;
    programs.nix-ld = {
      enable = true;
      libraries = with pkgs; [
        dbus
        expat
        glib
        libGL # libglvnd; it finds Mesa under /run/opengl-driver
        libx11
        libxcb
        nspr
        nss
        stdenv.cc.cc.lib
        zlib
      ];
    };

    environment = {
      systemPackages = with pkgs;
        [
          cbox-enter
          chromium
          cfg.claudeCode.package
          curl
          fd
          git
          google-chrome
          jaq
          python3
          ripgrep
          # Terminfo for whatever terminal the human ssh'd in from. ncurses'
          # own database is already in the system path and covers alacritty,
          # contour, foot, ghostty, rio, wezterm, st and the xterm/screen/tmux
          # families; kitty's entry is the one in common use that it lacks.
          # Deliberately not `environment.enableAllTerminfo`: that installs the
          # `.terminfo` *output* of a dozen terminal emulators, so each one has
          # to build, and any single failure takes system-path — and with it
          # the whole box — down. nixos-unstable's contour and rxvt-unicode do
          # not compile against gcc 16 today, which is exactly that.
          kitty.terminfo
        ]
        ++ lib.optional cfg.rtk.enable cfg.rtk.package;
      variables =
        {DISPLAY = ":99";}
        // lib.optionalAttrs cfg.persist.project.shellHistory {
          HISTFILE = "${persistProjectDir}/bash_history";
          HISTFILESIZE = "100000";
          HISTSIZE = "100000";
        };
    };
    # Several shells (cbox attach) append rather than overwrite each other.
    programs.bash.interactiveShellInit = lib.mkIf cfg.persist.project.shellHistory "shopt -s histappend";
    documentation.enable = false;

    # Mesa at /run/opengl-driver, the one place Xvfb's GLX and libglvnd look
    # for drivers. Without it Xvfb offers GLX with no visuals and EGL finds no
    # vendor, so anything that draws with OpenGL fails on :99. Software only:
    # llvmpipe for GL, lavapipe for Vulkan. A virtio-gpu/virgl device would
    # be faster but hands the guest's GL stream to a renderer on the host.
    # Mesa and its LLVM add about 800 MiB to the image.
    hardware.graphics.enable = lib.mkDefault true;

    systemd.services = {
      cbox-xvfb = {
        description = "Virtual display :99";
        wantedBy = ["multi-user.target"];
        serviceConfig = {
          User = "agent";
          Group = "users";
          ExecStart = "${pkgs.xvfb}/bin/Xvfb :99 -screen 0 ${cfg.display} -nolisten tcp";
          Restart = "always";
        };
      };
      # Guest-local only; `cbox view` reaches it through the ssh tunnel.
      cbox-vnc = {
        description = "VNC view of display :99";
        wantedBy = ["multi-user.target"];
        after = ["cbox-xvfb.service"];
        bindsTo = ["cbox-xvfb.service"];
        serviceConfig = {
          User = "agent";
          Group = "users";
          ExecStart = "${pkgs.tigervnc}/bin/x0vncserver -display :99 -rfbport 5900 -localhost -SecurityTypes None -AlwaysShared";
          Restart = "always";
          RestartSec = 1;
        };
      };

      # Applies the session's settings, then touches /run/cbox/ready. cbox
      # waits for that file before starting the agent, so a failure here
      # fails closed: the session never starts.
      cbox-setup = {
        description = "Apply per-session cbox settings";
        wantedBy = ["multi-user.target"];
        after = ["nftables.service"];
        unitConfig.RequiresMountsFor = ["/work"];
        path = with pkgs; [coreutils kmod nftables util-linux];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          set -euo pipefail
          modprobe qemu_fw_cfg || true
          cred() { cat "${fwcfg}/$1/raw"; }
          has() { [ -e "${fwcfg}/$1/raw" ]; }

          umask 077
          install -d -m 0755 /run/cbox
          cred hostkey > /run/cbox/ssh_host_ed25519_key
          cred authorized_keys > /run/cbox/authorized_keys
          chmod 0644 /run/cbox/authorized_keys
          if has env; then
            cred env > /run/cbox/env
            chown agent:users /run/cbox/env
            chmod 0400 /run/cbox/env
          fi

          if has lan && [ "$(cred lan)" = 1 ]; then
            nft delete table inet cbox-egress
          fi

          # cbox --devshell. The directory being there is what asks cbox-enter
          # for the devshell, and it's the agent's, which cbox-devshell runs
          # as. The mode beside it is root's, like the rest of /run/cbox.
          if has devshell; then
            case $(cred devshell) in
              auto | always)
                install -d -o agent -g users -m 0700 /run/cbox/devshell
                cred devshell > /run/cbox/devshell-mode
                chmod 0644 /run/cbox/devshell-mode
                ;;
            esac
          fi

          # Another box had /work, or a directory in or around it, open when
          # this one started. Locks don't reach across boxes, so what keeps
          # state in /work behind one can look here and go elsewhere.
          if has shared && [ "$(cred shared)" = 1 ]; then
            touch /run/cbox/shared
          fi

          # Host git executes hooks and config from .git (core.fsmonitor on
          # every `git status`). Read-only mode makes .git a read-only mount
          # point: not writable, not renamable, not replaceable.
          mode=ro
          if has git; then mode=$(cred git); fi
          g=/work/.git
          if [ "$mode" = ro ] && { [ -d "$g" ] || [ -f "$g" ]; }; then
            mount --bind "$g" "$g"
            mount -o remount,bind,ro "$g"
          fi

          # Conveniences, not protections, so these fail open: a box that
          # can't restore its state still starts.
          if has persist-global; then
            cred persist-global | runuser -u agent -- ${persistGlobalSetup} \
              || echo "cbox-setup: could not restore settings from earlier boxes" >&2
          fi
          ${lib.optionalString persistingProject ''
            runuser -u agent -- ${persistProjectSetup} \
              || echo "cbox-setup: could not set up ${persistProjectDir}" >&2
          ''}

          touch /run/cbox/ready
        '';
      };
    };

    systemd.tmpfiles.settings."10-cbox" = {
      "/tmp/.X11-unix".d = {
        mode = "1777";
        user = "root";
        group = "root";
      };
      "/home/agent/.claude".d = {
        mode = "0700";
        user = "agent";
        group = "users";
      };
      "/home/agent/.claude/CLAUDE.md"."L+".argument = "${agentNotes}";
      "/home/agent/.claude/RTK.md" = lib.mkIf cfg.rtk.enable {"L+".argument = "${rtkNotes}";};
      "/home/agent/.claude/settings.json".f = lib.mkIf (cfg.claudeCode.settings != {}) {
        mode = "0600";
        user = "agent";
        group = "users";
        argument = builtins.toJSON cfg.claudeCode.settings;
      };
      # Best effort: skips first-run onboarding and the /work trust prompt.
      "/home/agent/.claude.json".f = {
        mode = "0600";
        user = "agent";
        group = "users";
        argument = builtins.toJSON {
          hasCompletedOnboarding = true;
          projects."/work".hasTrustDialogAccepted = true;
        };
      };
    };
  };
}
