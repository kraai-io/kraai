{
  perSystem = {
    baseline,
    config,
    lib,
    pkgs,
    ...
  }: let
    evalRustToolchain = baseline.rust.rustBin.stable.latest.default;

    wrapReleaseBinary = {
      member,
      binary,
      wrapperArgs,
      share ? null,
    }: let
      crate = baseline.crates.${member};
    in
      pkgs.runCommand "${binary}-${crate.version}" {
        nativeBuildInputs = [pkgs.makeBinaryWrapper];
        passthru.unwrapped = crate;
        meta = (crate.meta or {}) // {mainProgram = binary;};
      } ''
        mkdir -p "$out/bin"
        cp ${crate}/bin/* "$out/bin/"
        wrapProgram "$out/bin/${binary}" ${wrapperArgs}
        ${lib.optionalString (share != null) ''cp -r ${share}/share "$out/"''}
      '';

    kraaiDesktopEntry = pkgs.makeDesktopItem {
      name = "kraai";
      desktopName = "Kraai";
      comment = "Coding agent harness";
      exec = "kraai";
      icon = "kraai";
      terminal = true;
      categories = ["Development"];
    };
    kraaiDesktopShare = pkgs.runCommand "kraai-desktop-share" {nativeBuildInputs = [pkgs.resvg];} ''
      icon=${../assets/brand/svg/favicon.svg}
      hicolor="$out/share/icons/hicolor"
      install -Dm444 "$icon" "$hicolor/scalable/apps/kraai.svg"
      for size in 16 24 32 48 64 128 256 512; do
        mkdir -p "$hicolor/''${size}x$size/apps"
        resvg -w "$size" -h "$size" "$icon" "$hicolor/''${size}x$size/apps/kraai.png"
      done
      install -Dm444 ${kraaiDesktopEntry}/share/applications/kraai.desktop "$out/share/applications/kraai.desktop"
    '';

    frontendPackage = {
      member,
      binary,
      share ? null,
    }:
      wrapReleaseBinary {
        inherit member binary share;
        wrapperArgs = ''
          --set-default SSL_CERT_FILE ${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt \
          --prefix PATH : ${lib.makeBinPath [pkgs.ripgrep pkgs.bubblewrap]} \
          --set KRAAI_SCRIPT_RUNTIME_ROOTS /nix/store
        '';
      };

    kraai = frontendPackage {
      member = "kraai-tui";
      binary = "kraai";
      share = kraaiDesktopShare;
    };
    kraai-acp = frontendPackage {
      member = "kraai-acp";
      binary = "kraai-acp";
    };
    kraai-headless = frontendPackage {
      member = "kraai-headless";
      binary = "kraai-headless";
    };
    kraai-perf = frontendPackage {
      member = "kraai-perf";
      binary = "kraai-perf";
    };

    kraai-eval = wrapReleaseBinary {
      member = "kraai-eval";
      binary = "kraai-eval";
      wrapperArgs = ''
        --set-default SSL_CERT_FILE ${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt \
        --set-default KRAAI_EVAL_TASKS ${../evals/tasks} \
        --set-default KRAAI_EVAL_HARBOR ${../evals/harbor} \
        --set-default KRAAI_EVAL_VIEWER_ASSETS ${config.packages.kraai-eval-viewer} \
        --set-default KRAAI_EVAL_RUST_TOOLCHAIN ${evalRustToolchain} \
        --prefix PATH : ${lib.makeBinPath [
          kraai-headless
          pkgs.bubblewrap
          pkgs.clang
          pkgs.coreutils
          pkgs.findutils
          pkgs.git
          pkgs.gnutar
          pkgs.docker-client
          pkgs.docker-compose
          pkgs.gnused
          pkgs.pkg-config
          pkgs.ripgrep
          pkgs.systemd
          pkgs.nix
          pkgs.uv
          pkgs.python312
          evalRustToolchain
        ]}
      '';
    };
    runtimeNode = baseline.crates.kraai-runtime-node;
    runtimeNodeModules = pkgs.importNpmLock.buildNodeModules {
      npmRoot = ../packages/runtime;
      inherit (pkgs) nodejs;
    };
  in {
    packages = {
      inherit kraai kraai-acp kraai-headless kraai-perf kraai-eval;
      default = kraai;
    };

    checks = {
      sessions-vm = import ./sessions-vm.nix {
        inherit pkgs kraai-acp;
      };
      sandbox-vm = import ./sandbox-vm.nix {
        inherit pkgs;
        sandboxTests = baseline.testBinaries.kraai-sandbox;
      };
      node = pkgs.stdenv.mkDerivation {
        name = "kraai-runtime-node-check";
        src = lib.fileset.toSource {
          root = ../.;
          fileset = lib.fileset.unions [
            ../packages/runtime/index.cjs
            ../packages/runtime/package.json
            ../packages/runtime/package-lock.json
            ../packages/runtime/scripts
            ../packages/runtime/test
          ];
        };
        nativeBuildInputs = [pkgs.binutils pkgs.bubblewrap pkgs.nodejs];
        env = {
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
          KRAAI_RUNTIME_ARTIFACTS = builtins.toJSON {
            addon = "${lib.getLib runtimeNode}/lib/libkraai_runtime_node.so";
            host = "${baseline.crates.kraai-nushell-runtime}/bin/kraai-nushell-host";
            exporter = "${runtimeNode}/bin/export-types";
          };
        };
        buildPhase = ''
          export HOME="$TMPDIR"
          cd packages/runtime
          ln -s ${runtimeNodeModules}/node_modules node_modules
          node scripts/build.mjs
          npm run typecheck
          npm test
        '';
        installPhase = ''
          touch "$out"
        '';
      };
    };
  };
}
