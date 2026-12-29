#!/usr/bin/env bash
# Use -p for focused development tests. No arguments and --full run the
# integration checks used by CI. Live IronForge E2E runs separately.
set -euo pipefail

cd "$(dirname "$0")/.."

usage() {
    echo "usage: scripts/check.sh [--full | --storage | -p PACKAGE [cargo test arguments...]]"
    echo "--storage previews worktree build storage with cargoy (no tests or removals)"
}

use_cargoy() { [[ -z "${CARGOY_DISABLE:-}" ]] && command -v cargoy >/dev/null 2>&1; }

case "${1:-}" in
    -p|--package)
        if [[ -z "${2:-}" || "$2" == -* ]]; then
            usage >&2
            exit 2
        fi
        if use_cargoy; then
            exec cargoy test --locked "$@"
        fi
        exec cargo test --locked "$@"
        ;;
    --storage)
        if (( $# != 1 )); then usage >&2; exit 2; fi
        if ! command -v cargoy >/dev/null 2>&1; then
            echo "--storage requires cargoy on PATH" >&2
            exit 127
        fi
        df -h .
        cargoy doctor
        # --merged also includes stale targets. Never forward deletion flags.
        exec cargoy gc --merged --sizes
        ;;
    -h|--help) usage; exit 0 ;;
    --full|"") ;;
    *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then
    usage >&2
    exit 2
fi

step() { printf '\n==> %s\n' "$*"; }

step "cargo fmt --check"
cargo fmt --all --check

step "cargo clippy"
if use_cargoy; then
    cargoy clippy --workspace --all-targets --locked -- -D warnings
else
    cargo clippy --workspace --all-targets --locked -- -D warnings
fi

step "man pages are generated"
bash scripts/gen-man.sh --check

step "release packaging"
bash scripts/ci/test-release.sh
python3 scripts/ci/test-release-channels.py

step "cargo test"
if use_cargoy; then
    cargoy test --workspace --locked
else
    cargo test --workspace --locked
fi

step "cargo audit"
if cargo audit --version >/dev/null 2>&1; then
    cargo audit
else
    echo "cargo-audit not installed; skipped (cargo install cargo-audit)" >&2
fi

# ifg-client must stay free of CLI, terminal and config-file crates (§2).
step "ifg-client dependency boundary"
forbidden='^(clap|comfy-table|toml|keyring|rpassword) '
if violations=$(cargo tree -p ifg-client -e normal --prefix none --locked | grep -E "$forbidden"); then
    echo "ifg-client depends on CLI-only crates:" >&2
    echo "$violations" >&2
    exit 1
fi

step "all checks passed"
