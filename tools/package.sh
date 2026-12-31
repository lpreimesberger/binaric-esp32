#!/usr/bin/env bash
# Packs the kernels for both boards and charm into dist/ for a release. Build them before:
#   cargo build --release -p charm; cd firmware; cargo build --release
#   cargo build --release --features rlcd42 --target-dir target/rlcd42
#
# The files keep their places, so tools/install.sh works in the unpacked directory as it is.
set -euo pipefail
cd "$(dirname "$0")/.."

version() { sed -n 's/^version = "\([0-9][0-9A-Za-z.+-]*\)"$/\1/p' "$1/Cargo.toml" | head -n 1; }

VERSION=$(version firmware)
[[ -n $VERSION ]] || { echo "package.sh: no version in firmware/Cargo.toml" >&2; exit 1; }
[[ $(version charm) == "$VERSION" ]] || {
    echo "package.sh: firmware is $VERSION, but charm is $(version charm)" >&2
    exit 1
}

NAME=binaric-esp32-$VERSION-x86_64-linux
FILES=(
    README.md LICENSE-APACHE LICENSE-MIT THIRD-PARTY-NOTICES
    tools/install.sh firmware/partitions.csv
    firmware/target/xtensa-esp32s3-none-elf/release/kernel
    firmware/target/rlcd42/xtensa-esp32s3-none-elf/release/kernel
    target/release/charm
)
mkdir -p dist
tar -czf "dist/$NAME.tar.gz" --owner=0 --group=0 --transform "s|^|$NAME/|" "${FILES[@]}"
(cd dist && sha256sum -- "$NAME.tar.gz" >SHA256SUMS)
echo "$VERSION"
