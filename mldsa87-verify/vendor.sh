#!/bin/bash
# Fetches mldsa-native from upstream and compares it with csrc/, or replaces csrc/ with it.
# usage: vendor.sh --check | --update
set -euo pipefail
url=https://github.com/pq-code-package/mldsa-native
tag=v2.1.0
commit=c9999d77599a9f0f0281ad745ad59a83f177b22c
# The assembly backends, which this crate does not compile.
omitted=(mldsa/mldsa_native_asm.S mldsa/src/native mldsa/src/fips202/native)

[[ ${1-} == --check || ${1-} == --update ]] || { sed -n '2,3p' "$0"; exit 2; }
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$tag" "$url" "$tmp/src"
got=$(git -C "$tmp/src" rev-parse HEAD)
[[ $got == "$commit" ]] || { echo "$tag is now $got, not $commit" >&2; exit 1; }
mkdir "$tmp/new"
cp -r "$tmp/src/mldsa" "$tmp/src/LICENSE" "$tmp/new"
for f in "${omitted[@]}"; do rm -r "$tmp/new/$f"; done

if [[ $1 == --update ]]; then
    rm -rf csrc
    cp -r "$tmp/new" csrc
    find csrc tests/vectors -type f | LC_ALL=C sort | xargs sha256sum > SHA256SUMS
fi
diff -r "$tmp/new" csrc
sha256sum --check --quiet SHA256SUMS
echo "csrc/ matches $url $tag ($commit)"
