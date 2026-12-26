#!/bin/sh
# Cargo in the ARM64 container with the phone's libraries. Example: sh cargo.sh test
set -eu
cd "$(dirname "$0")"
exec docker run --rm -v wilson-cargo:/root/.cargo/registry -v "$PWD:/src" -w /src -e CARGO_TARGET_DIR=/src/target/phone wilson-rust cargo "$@"
