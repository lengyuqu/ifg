#!/usr/bin/env bash
# End-to-end tests (design doc §7.1): drives the real `ifg` binary against a
# live IronForge instance. Default target is the local Docker compose setup:
#
#   cp deploy/.env.example deploy/.env   # set IRONFORGE_JWT_SECRET
#   docker compose -f deploy/docker-compose.yml up -d
#   scripts/e2e.sh
#
# Environment: IFG_E2E_URL (default http://localhost:8080), IFG_E2E_PAT
# (skip bootstrap; for instances with registration disabled).
set -euo pipefail
cd "$(dirname "$0")/.."

# Fork-mirror recovery runs separately from the default suite.
# Select it explicitly so a baseline pass never claims this extra coverage.
case "${1:-}" in
    ""|--workflows|--ci-triage|--dashboard-output|--issue-collab|--repo-files|--extension-skill|--release-assets|--repo-policy|--repo-ops|--ci-events|--issue-search|--pr-workflow|--projects|--release-trust|--auth-refresh|--collab-registry|--collab-context|--project-links|--issue-pr-actions|--search-output|--automation-git|--org-projects|--ci-scopes|--org-grants|--build-provenance|--recovery|--pr-review-flow|--query-filters|--cli-automation|--project-lifecycle|--repo-merge-policy|--release-targets|--issue-lifecycle|--project-presentation|--list-query|--pr-desk|--repo-tools|--owner-search|--issue-artifacts|--issue-develop|--cache-key|--script-compat|--issue-pr-inputs|--run-compat|--artifact-lifecycle|--exact-search|--team-review|--numeric-projects|--repo-governance) unset IFG_E2E_FORK_MIRROR ;;
    --fork-mirror) export IFG_E2E_FORK_MIRROR=1 ;;
    *) echo 'usage: scripts/e2e.sh [--fork-mirror|--workflows|--ci-triage|--dashboard-output|--issue-collab|--repo-files|--extension-skill|--release-assets|--repo-policy|--repo-ops|--ci-events|--issue-search|--pr-workflow|--projects|--release-trust|--auth-refresh|--collab-registry|--collab-context|--project-links|--issue-pr-actions|--search-output|--automation-git|--org-projects|--ci-scopes|--org-grants|--build-provenance|--recovery|--pr-review-flow|--query-filters|--cli-automation|--project-lifecycle|--repo-merge-policy|--release-targets|--issue-lifecycle|--project-presentation|--list-query|--pr-desk|--repo-tools|--owner-search|--issue-artifacts|--issue-develop|--cache-key|--script-compat|--issue-pr-inputs|--run-compat|--artifact-lifecycle|--exact-search|--team-review|--numeric-projects|--repo-governance]' >&2; exit 2 ;;
esac

# The self-hosted checkout can be inside a user's home directory. Cargo
# discovers registry overrides from cwd, independently of --manifest-path.
manifest="$PWD/Cargo.toml"
if [[ "${IFG_E2E_ISOLATE_CARGO:-}" == 1 ]]; then
    cd /
fi

# `cargo test -p ifg-e2e` alone would not rebuild the `ifg` binary the tests
# drive, so build it explicitly first.
# Only an explicit release acceptance run may skip that build. Never silently
# fall back to the debug CLI when the requested archive is missing.
if [[ -n "${IFG_E2E_BINARY+x}" ]]; then
    if [[ "$IFG_E2E_BINARY" != /* || ! -f "$IFG_E2E_BINARY" || ! -x "$IFG_E2E_BINARY" ]]; then
        echo 'IFG_E2E_BINARY must be an absolute path to an executable file.' >&2
        exit 2
    fi
    export CARGO_BIN_EXE_ifg="$IFG_E2E_BINARY"
    printf 'ifg release binary: %s\n' "$CARGO_BIN_EXE_ifg" >&2
else
    cargo build --manifest-path "$manifest" -p ifg --locked
fi

# `ifg-e2e` does not depend on the `ifg` binary, so cargo does not set
# CARGO_BIN_EXE_ifg for it. assert_cmd then guesses the binary from the test
# executable's location, which breaks when cargo places test executables
# elsewhere (newer cargo build-dir layouts). Point at the binary just built.
if [[ -z "${CARGO_BIN_EXE_ifg:-}" ]]; then
    target_dir="$(cargo metadata --manifest-path "$manifest" --no-deps --format-version 1 --locked \
        | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
    target_dir="$(printf '%s' "$target_dir" | sed 's|\\\+|/|g')" # JSON-escaped Windows separators
    ifg_bin="$target_dir/debug/ifg"
    [[ -x "$ifg_bin" ]] || ifg_bin="$ifg_bin.exe"
    if [[ ! -x "$ifg_bin" ]]; then
        echo "error: built ifg binary not found under $target_dir/debug" >&2
        exit 1
    fi
    export CARGO_BIN_EXE_ifg="$ifg_bin"
fi

case "${1:-}" in
    --collab-context)
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test collab_context --locked -- --ignored --nocapture
        ;;
    --exact-search|--team-review|--numeric-projects|--repo-governance)
        case "$1" in
            --exact-search) suite=search ;;
            --team-review) suite=team_review ;;
            --numeric-projects) suite=projects ;;
            --repo-governance) suite=governance ;;
        esac
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p2_016_$suite" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --script-compat|--issue-pr-inputs|--run-compat|--artifact-lifecycle)
        case "$1" in
            --script-compat) suite=scripts ;;
            --issue-pr-inputs) suite=issue_pr ;;
            --run-compat) suite=run ;;
            --artifact-lifecycle) suite=artifacts ;;
        esac
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p1_016_$suite" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --owner-search|--issue-artifacts|--issue-develop|--cache-key)
        case "$1" in
            --owner-search) suite=owner_search ;;
            --issue-artifacts) suite=artifacts ;;
            --issue-develop) suite=develop ;;
            --cache-key) suite=cache ;;
        esac
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p2_015_$suite" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --project-presentation|--list-query|--pr-desk|--repo-tools)
        case "$1" in
            --project-presentation) suite=projects ;;
            --list-query) suite=query ;;
            --pr-desk) suite=pr_desk ;;
            --repo-tools) suite=repo_tools ;;
        esac
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p1_015_$suite" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --project-links|--issue-pr-actions|--search-output|--automation-git|--recovery|--pr-review-flow|--query-filters|--cli-automation)
        suite=${1#--}
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p1_${suite//-/_}" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --project-lifecycle|--repo-merge-policy|--release-targets|--issue-lifecycle)
        suite=${1#--}
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p2_${suite//-/_}" --locked -- --ignored --nocapture --test-threads=1
        ;;
    --projects|--release-trust|--auth-refresh|--collab-registry|--org-projects|--ci-scopes|--org-grants|--build-provenance)
        suite=${1#--}
        exec cargo test --manifest-path "$manifest" -p ifg-e2e --test "p2_${suite//-/_}" --locked -- --ignored --nocapture
        ;;
esac
if [[ "${1:-}" == --workflows ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test workflows --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --ci-triage ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test ci_triage --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --ci-events ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p1_ci_events --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --dashboard-output ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test dashboard_output --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --issue-collab ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p1_issue_collab --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --issue-search ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p1_issue_search --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --repo-files ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p2_repo_files --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --repo-policy ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p2_repo_policy --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --release-assets ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p2_release_assets --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --extension-skill ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p2_extension_skill --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --pr-workflow ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p1_pr_workflow --locked -- --ignored --nocapture
fi
if [[ "${1:-}" == --repo-ops ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p1_repo_ops --locked -- --ignored --nocapture
fi
if [[ "${IFG_E2E_FORK_MIRROR:-}" == 1 ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test e2e --locked fork_pull_request_checkout_and_update -- --ignored --nocapture
fi
exec cargo test --manifest-path "$manifest" -p ifg-e2e --test e2e --locked -- --ignored --nocapture
