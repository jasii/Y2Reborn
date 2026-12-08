#!/bin/sh
# Linux check for a Reborn tree: fmt, clippy (warnings are errors) and tests, in a container
# with the pinned toolchain. All three run even if one fails; the exit code is non-zero if any did.
# Clippy allows unnecessary_cast: one upstream reborn-audio error is the baseline (docs/FORK.md).
# Usage: tools/dev/check-docker.sh [tree]   (default: this repository)
# The target dir lives in a named volume per tree, so the Mac checkout stays clean.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
tree=$(cd "${1:-$here/../..}" && pwd)
image=reborn-check:1.99.0-ssl
key=$(printf '%s' "$tree" | cksum | cut -d' ' -f1)

if ! docker image inspect "$image" >/dev/null 2>&1; then
    docker build -t "$image" -f "$here/Dockerfile.check" "$here"
fi

exec docker run --rm \
    -v "$tree":/src \
    -v "reborn-check-cargo-$key":/usr/local/cargo/registry \
    -v "reborn-check-target-$key":/target \
    -e CARGO_TARGET_DIR=/target \
    -w /src "$image" sh -c '
rc=0
echo "== fmt";    cargo fmt --all --check || rc=1
echo "== clippy"; cargo clippy --workspace --all-targets -- -D warnings -A clippy::unnecessary_cast || rc=1
echo "== test";   cargo test --workspace --locked --no-fail-fast || rc=1
exit $rc
'
