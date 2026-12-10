{
  baseline = {
    formatters = {
      json.enable = true;
      just.enable = true;
      yaml.enable = true;
    };
    rust = {
      enable = true;
      deny.settings = {
        advisories.ignore = [
          {
            id = "RUSTSEC-2026-0194";
            reason = "quick-xml via wayland-scanner parses bundled protocol XML at build time only";
          }
          {
            id = "RUSTSEC-2026-0195";
            reason = "quick-xml via wayland-scanner parses bundled protocol XML at build time only";
          }
          {
            id = "RUSTSEC-2026-0628";
            reason = "calamine via nu-command 0.117, which pins ^0.38; nushell main has 0.39 (nushell/nushell#19723), remove on nushell 0.118";
          }
        ];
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
          "Unlicense"
          "Zlib"
        ];
        sources.allow-git = ["https://github.com/Aleph-Alpha/ts-rs"];
      };
    };
  };

  perSystem = {
    baseline,
    pkgs,
    ...
  }: {
    treefmt.settings.formatter.baseline-lock.excludes = ["evals/**"];

    baseline.rust = {
      # Its macro emits items in HashMap order, so every build of a parser crate gets a
      # different crate hash and cached dependents stop linking against a rebuilt copy.
      crates.pest_consume_macros.patch = ''
        substituteInPlace src/make_parser.rs --replace-fail \
          'use std::collections::HashMap;' \
          'use std::collections::BTreeMap as HashMap;'
      '';

      tests = {
        kraai-eval = {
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
        kraai-sandbox = {
          inputs = [pkgs.bubblewrap];
          vm = true;
        };
      };
    };
  };
}
