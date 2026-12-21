#!/usr/bin/env bash
# Build release artifacts locally or in the GitHub Actions release workflow.
#
# Usage: scripts/release.sh [--windows]
#   (no flag)  macOS host: apple targets (native) + musl targets (cargo zigbuild)
#   --windows  Windows host (Git Bash): native x86_64-pc-windows-msvc
#
# Products in dist/:
#   ifg-<version>-<target>.tar.gz            (binary at the archive top level)
#   ifg-<version>-x86_64-pc-windows-msvc.zip (--windows; ifg.exe + man/)
#   SHA256SUMS
set -euo pipefail
cd "$(dirname "$0")/.."

step() { printf '\n==> %s\n' "$*"; }

MODE="${1:-}"
case "$MODE" in
    ""|--unix) MODE="unix" ;;
    --windows) MODE="windows" ;;
    *) echo "usage: $0 [--windows]" >&2; exit 2 ;;
esac

VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
if [ -z "$VERSION" ]; then
    echo "error: could not read the workspace version" >&2
    exit 1
fi
echo "ifg release ${VERSION} (${MODE})"

# Use the same explicit directory for Cargo and packaging. A stale binary
# can exist under target/ when the caller builds into a separate cache.
target_dir="${CARGO_TARGET_DIR:-target}"
mkdir -p dist
stage=$(mktemp -d dist/.release.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT

# Leave earlier archives and unrelated evidence alone. Only replace the
# manifest after every archive from this invocation has been built.
finish() {
    mv "$stage"/ifg-* dist/
    mv "$stage/SHA256SUMS" dist/SHA256SUMS
    cat dist/SHA256SUMS
}

if [ "$MODE" = "windows" ]; then
    TARGET="x86_64-pc-windows-msvc"

    step "rustup target"
    rustup target add "$TARGET" >/dev/null

    step "cargo build --release (windows)"
    cargo build --release --locked -p ifg --target-dir "$target_dir" --target "$TARGET"

    step "package"
    cp "$target_dir/$TARGET/release/ifg.exe" "$stage/ifg.exe"
    cp -R man "$stage/man"
    # bsdtar (shipped with Windows 10+) writes standard `/` separators; the
    # Compress-Archive fallback produces `\` entries that Unix unzip rejects.
    if [ -x /c/Windows/System32/tar.exe ]; then
        (
            cd "$stage"
            /c/Windows/System32/tar.exe -a -cf "ifg-$VERSION-$TARGET.zip" ifg.exe man
        )
    else
        powershell.exe -NoProfile -NonInteractive -Command \
            "Compress-Archive -LiteralPath '$stage/ifg.exe','$stage/man' -DestinationPath '$stage/ifg-$VERSION-$TARGET.zip' -Force"
    fi
    rm -rf "$stage/ifg.exe" "$stage/man"

    step "SHA256SUMS"
    (
        cd "$stage"
        if command -v sha256sum >/dev/null 2>&1; then
            # -t keeps the documented "<sha256>  <name>" text format; without
            # it Windows coreutils marks binary files with a leading `*`.
            sha256sum -t ifg-*.zip > SHA256SUMS
        else
            shasum -a 256 ifg-*.zip > SHA256SUMS
        fi
    )
    finish

    step "done — dist/ifg-$VERSION-$TARGET.zip (+ SHA256SUMS)"
    exit 0
fi

APPLE_TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
MUSL_TARGETS=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)

step "rustup targets"
rustup target add "${APPLE_TARGETS[@]}" "${MUSL_TARGETS[@]}" >/dev/null

step "cargo build --release (apple)"
for target in "${APPLE_TARGETS[@]}"; do
    cargo build --release --locked -p ifg --target-dir "$target_dir" --target "$target"
done

step "cargo zigbuild --release (musl)"
for target in "${MUSL_TARGETS[@]}"; do
    cargo zigbuild --release --locked -p ifg --target-dir "$target_dir" --target "$target"
done

step "package"
for target in "${APPLE_TARGETS[@]}" "${MUSL_TARGETS[@]}"; do
    # Binary named `ifg` at the archive top level: stable inner name for
    # package managers, `tar xzf … && ./ifg --version` works, and the
    # version/target stays in the archive name.
    cp "$target_dir/$target/release/ifg" "$stage/ifg"
    cp -R man "$stage/man"
    # The archive carries the binary plus the generated man pages.
    # Omit macOS AppleDouble sidecars, which appear as files on Linux.
    COPYFILE_DISABLE=1 tar -C "$stage" -czf "$stage/ifg-$VERSION-$target.tar.gz" ifg man
    rm -rf "$stage/ifg" "$stage/man"
done

step "SHA256SUMS"
(
    cd "$stage"
    shasum -a 256 ifg-*.tar.gz > SHA256SUMS
)
finish

step "done — dist/ifg-*.tar.gz (+ SHA256SUMS) for ${VERSION}"
