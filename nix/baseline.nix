{
  baseline = {
    formatters = {
      json.enable = true;
      just.enable = true;
      yaml.enable = true;
    };
    rust = {
      enable = true;
      dynamicDerivations.enable = true;
      deny.settings = {
        licenses.allow = [
          "Apache-2.0"
          "BSD-2-Clause"
          "BSD-3-Clause"
          "BSL-1.0"
          "CC0-1.0"
          "CC-PDDC"
          "CDLA-Permissive-2.0"
          "ISC"
          "MIT"
          "MPL-2.0"
          "Unicode-3.0"
          "Unicode-DFS-2016"
          "Unlicense"
          "Zlib"
        ];
        sources.allow-git = [
          "https://github.com/Aleph-Alpha/ts-rs"
          "https://github.com/ominit/baseline"
        ];
      };
    };
  };

  perSystem = {
    baseline,
    pkgs,
    ...
  }: {
    baseline.rust = {
      tests = {
        kraai-eval = {
          fuzz = false;
          inputs = [
            pkgs.clang
            pkgs.coreutils
            pkgs.findutils
            pkgs.git
          ];
          env = {
            KRAAI_EVAL_ASSETS = "${../evals}";
            KRAAI_EVAL_RUST_TOOLCHAIN = "${baseline.rust.rustBin.stable.latest.default}";
          };
        };
        kraai-nushell-runtime = {
          inputs = [pkgs.bubblewrap];
          vm = true;
        };
        kraai-perf = {
          inputs = [pkgs.bubblewrap];
          perf = true;
          vm = true;
        };
        kraai-sandbox = {
          inputs = [pkgs.bubblewrap];
          vm = true;
        };
      };
    };
  };
}
