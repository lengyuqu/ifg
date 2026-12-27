#!/usr/bin/env bash
# Exercise real staging, archiving and checksums without requiring cross tools.
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/scripts" "$tmp/dist/previous" "$tmp/tools"
cp scripts/release.sh scripts/e2e.sh "$tmp/scripts/"
cp -R Cargo.toml man "$tmp/"
cd "$tmp"
export PATH="$tmp/tools:$PATH" CARGO_TARGET_DIR="$tmp/custom target"
printf '#!/bin/bash\nexit 0\n' > tools/rustup
cat > tools/cargo <<'CARGO'
#!/usr/bin/env bash
set -eu
while [[ $# -gt 0 ]]; do
    case "$1" in
        --target) target="$2"; shift ;;
        --target-dir) CARGO_TARGET_DIR="$2"; shift ;;
    esac
    shift
done
if [[ "${FAIL_BUILD:-}" == 1 ]]; then exit 37; fi
mkdir -p "$CARGO_TARGET_DIR/$target/release" "target/$target/release"
echo stale > "target/$target/release/ifg"
echo correct > "$CARGO_TARGET_DIR/$target/release/ifg"
CARGO
chmod +x tools/*
echo retained > dist/previous/evidence
bash scripts/release.sh >/dev/null
archives=(dist/*.tar.gz)
test "${#archives[@]}" -eq 4
for file in "${archives[@]}"; do
    if COPYFILE_DISABLE=1 tar -tf "$file" | grep -E '(^|/)\._'; then exit 1; fi
    test "$(tar -xOf "$file" ifg)" = correct
    tar -xOf "$file" man/ifg.1 | cmp man/ifg.1 -
done
cp dist/SHA256SUMS expected
if FAIL_BUILD=1 bash scripts/release.sh >/dev/null; then exit 1; fi
test -f dist/previous/evidence
cmp expected dist/SHA256SUMS
(cd dist && shasum -a 256 -c SHA256SUMS)

# A selected candidate must take precedence over any stale test binary.
cat > tools/cargo <<'CARGO'
#!/usr/bin/env bash
set -eu
test "$1" = test
test "$CARGO_BIN_EXE_ifg" = "$EXPECTED_BINARY"
"$CARGO_BIN_EXE_ifg"
CARGO
export EXPECTED_BINARY="$tmp/candidate ifg"
printf '#!/usr/bin/env bash\necho candidate\n' >"$EXPECTED_BINARY"
chmod +x "$EXPECTED_BINARY"
test "$(IFG_E2E_BINARY="$EXPECTED_BINARY" CARGO_BIN_EXE_ifg=stale bash scripts/e2e.sh --repo-merge-policy)" = candidate
for invalid in '' relative "$tmp/missing" "$tmp"; do
    rc=0
    IFG_E2E_BINARY="$invalid" bash scripts/e2e.sh --issue-lifecycle 2>/dev/null || rc=$?
    test "$rc" = 2
done
