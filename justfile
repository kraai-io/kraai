help:
    @just --list

update-rust-deps:
    cargo upgrade
    cargo update
    nix fmt

update-rust-deps-full:
    cargo upgrade --incompatible
    cargo update
    nix fmt

test:
    cargo nextest run --all-features

clean:
    cargo clean

build:
    cargo build --locked -p kraai-tui --bin kraai

build-acp:
    cargo build --locked -p kraai-acp --bin kraai-acp

[positional-arguments]
perf *args:
    nix develop --command baseline perf "$@"

profile test:
    cargo flamegraph --profile profiling -p kraai-perf --test workloads --cmd "record --call-graph dwarf,16384 --user-callchains -o target/perf.data" --output target/flamegraph.svg -- --exact {{ test }}

[positional-arguments]
run *args: build
    cargo run --locked -p kraai-tui -- "$@"

dev:
    cargo watch -w crates -c

format:
    nix fmt -- -c

lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

lint-fix:
    cargo clippy --workspace --all-targets --all-features --fix -- -D warnings

lint-fix-dirty:
    cargo clippy --workspace --all-targets --all-features --fix --allow-dirty -- -D warnings

test-harbor:
    uv run --locked --python python3.12 --project evals/harbor python -m unittest discover -s evals/harbor/tests
build-node:
    node packages/runtime/scripts/build.mjs

[script('bash')]
check-node test_script="test":
    set -euo pipefail
    "{{ just_executable() }}" build-node
    cd packages/runtime
    npm run typecheck
    npm run "{{ test_script }}"

[script('bash')]
build-eval-viewer:
    set -euo pipefail
    cd packages/eval-viewer
    npm ci --no-audit --no-fund
    npm run build

[script('bash')]
check-eval-viewer: build-eval-viewer
    set -euo pipefail
    cd packages/eval-viewer
    npm run typecheck
    npm test

check: format lint test test-harbor check-node check-eval-viewer

eval *args:
    nix run .#kraai-eval -- {{ args }}

eval-view: (eval "view" "--no-open" "--port" "3928")

[positional-arguments]
active-resources *agents:
    nix develop .#eval --command python3 assets/readme/active.py "$@"
    if [ "$#" = 0 ]; then nix develop .#eval --command python3 assets/readme/charts.py; fi

resources:
    nix develop .#eval --command python3 assets/readme/resources.py
    nix develop .#eval --command python3 assets/readme/charts.py
