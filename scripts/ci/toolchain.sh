#!/usr/bin/env bash
# CNB stage 1: assert the rust image matches what rust-toolchain.toml asks for.
# RUST_TOOLCHAIN is either an exact patch release or a channel name; the two
# are checked differently (see below).
set -euo pipefail

expected="${RUST_TOOLCHAIN:?RUST_TOOLCHAIN is not set; see .cnb.yml}"

echo "RUSTUP_HOME=${RUSTUP_HOME:-} CARGO_HOME=${CARGO_HOME:-}"

# If the cache volumes ever get mounted over the image's own cargo/rustup
# directories again, nothing is on PATH and the error below is the only clue.
command -v rustc >/dev/null 2>&1 || {
    echo "rustc not on PATH (PATH=$PATH); the cache volumes shadow the image toolchain, see .cnb.yml" >&2
    exit 1
}

rustc --version
cargo --version

have="$(rustc --version | cut -d' ' -f2)"

# Two modes:
#   channel (stable/beta/nightly) — rustc only ever reports a concrete version,
#     so an exact comparison is impossible. Assert the string is well-formed
#     and report what the channel resolved to.
#   exact patch release — compare verbatim, which is what turns a silently
#     re-tagged `rust:<version>` image into a red build instead of drift.
case "$expected" in
    stable|beta|nightly)
        if [[ ! "$have" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
            echo "unexpected rustc version for channel $expected: $have" >&2
            exit 1
        fi
        echo "channel $expected resolved to rustc $have"
        ;;
    *)
        if [ "$have" != "$expected" ]; then
            echo "rustc $have, but the image tag and rust-toolchain.toml say $expected" >&2
            echo "the rust:<tag> image was probably re-tagged; bump .cnb.yml and rust-toolchain.toml together" >&2
            exit 1
        fi
        ;;
esac

rustup component list --installed
