{inputs, ...}: {
  perSystem = {
    lib,
    system,
    pkgs,
    rustToolchain,
    withMold,
    self',
    ...
  }: let
    multiverse = inputs.multiverse.lib.mkMultiverse {
      inherit system;
      config.allowUnfreePredicate = pkg: lib.getName pkg == "claude-code";
    };
  in {
    devShells = {
      eval = self'.devShells.default.overrideAttrs (old: {
        nativeBuildInputs =
          old.nativeBuildInputs
          ++ [
            multiverse.versions.claude-code."2.1.332"
            multiverse.fast.versions.codex."0.172.0"
            multiverse.fast.versions.opencode."2.4.1"
            multiverse.fast.versions.pi-coding-agent."1.7.0"
            pkgs.git
            pkgs.tmux
          ];
      });

      default =
        (pkgs.mkShell.override {
          stdenv = withMold pkgs.clangStdenv;
        }) {
          buildInputs = with pkgs;
            [
              cargo-edit
              cargo-msrv
              cargo-watch
              cargo-deny
              cargo-nextest
              # Its tests build with nixpkgs rustc 1.99, which links LLVM 22 instead of 23 and
              # segfaults under coverage. We use the toolchain's llvm-tools, so the tool itself works.
              # Drop once https://github.com/NixOS/nixpkgs/pull/578990 reaches nixos-unstable.
              (cargo-llvm-cov.overrideAttrs {doCheck = false;})
              cargo-geiger
              cargo-crev
              cargo-flamegraph
              cargo-autoinherit
              inputs.crate2nix.packages.${system}.default
              samply
              rustToolchain
              rust-analyzer

              just
              uv
              python312
              nodejs
              typescript

              ripgrep
              findutils
              pkg-config
              openssl
            ]
            ++ lib.optionals stdenv.hostPlatform.isLinux [bubblewrap binutils docker-client docker-compose perf inferno valgrind]
            ++ lib.optionals stdenv.hostPlatform.isDarwin [darwin.cctools];
          # Nightly cargo defaults to a new build layout and metadata-only rlibs. The eval graders'
          # hidden-test builds, which kraai-eval's tests run with this cargo, need the stable ones.
          env = {
            CARGO_UNSTABLE_BUILD_DIR_NEW_LAYOUT = "false";
            CARGO_UNSTABLE_EMBED_METADATA = "true";
          };
        };
    };
  };
}
