{inputs, ...}: {
  perSystem = {
    baseline,
    config,
    lib,
    system,
    pkgs,
    ...
  }: let
    multiverse = inputs.multiverse.lib.mkMultiverse {
      inherit system;
      config.allowUnfreePredicate = pkg: lib.getName pkg == "claude-code";
    };
  in {
    baseline.devShell = {
      packages = with pkgs; [
        cargo-edit
        cargo-watch
        cargo-flamegraph

        uv
        python312
        nodejs

        ripgrep
        bubblewrap
        binutils
        docker-client
        docker-compose
        perf
        inferno
        valgrind
      ];
      env.KRAAI_EVAL_RUST_TOOLCHAIN = "${baseline.rust.rustBin.stable.latest.default}";
    };

    devShells.eval = config.devShells.default.overrideAttrs (old: {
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
  };
}
