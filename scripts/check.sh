#!/usr/bin/env bash
# Full local verification used by CI and before releases.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> cargo fmt"
cargo fmt --all -- --check

echo "==> clippy"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> tests"
cargo test --workspace --all-targets

echo "==> bridge serial transport tests (real-serial feature)"
cargo test -p openmesh-bridge --features real-serial --lib

echo "==> golden vectors drift"
cargo run -q -p openmesh-core --example gen_vectors
git diff --exit-code -- protocol/vectors || {
  echo "protocol/vectors is stale; commit the regenerated files" >&2
  exit 1
}

echo "==> simulator"
cargo run -q -p openmesh-sim

if [ -d apps/web/node_modules ]; then
  echo "==> web"
  pnpm --dir apps/web build
  pnpm --dir apps/web test -- --run
fi

echo "==> installer safety"
sh scripts/test-install-safety.sh

echo "==> docs, help corpus, OpenAPI coverage"
python3 scripts/check_docs.py
python3 scripts/check_help.py
python3 scripts/check_openapi.py

echo "==> release version surfaces"
python3 scripts/check_versions.py

echo "==> release tooling tests"
python3 -m unittest discover scripts/tests

echo "OK"
