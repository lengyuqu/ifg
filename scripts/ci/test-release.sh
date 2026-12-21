#!/usr/bin/env bash
# Exercise real staging, archiving and checksums without requiring cross tools.
set -euo pipefail
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/scripts" "$tmp/dist/previous" "$tmp/tools"
cp scripts/release.sh "$tmp/scripts/"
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
