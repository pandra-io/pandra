#!/bin/sh
# Fills a release template: dist/render.sh VERSION SHA256_SUM TEMPLATE OUT.
# SHA256_SUM is sha256.sum from dist/package.sh (`<hex>  pandra-<triple>.tar.gz` per line).
set -eu
VERSION=$1
SUMS=$2
TEMPLATE=$3
OUT=$4
sum_for() { awk -v f="pandra-$1.tar.gz" '$2 == f { print $1 }' "$SUMS"; }
# The smoke test installs only the x86_64 Linux archive, so an empty checksum for another target
# would otherwise reach a release asset that cannot be changed after publication.
for triple in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  [ -n "$(sum_for "$triple")" ] || { echo "render.sh: no checksum for $triple in $SUMS" >&2; exit 1; }
done
sed -e "s|@VERSION@|$VERSION|g" \
  -e "s|@SHA256_AARCH64_APPLE_DARWIN@|$(sum_for aarch64-apple-darwin)|g" \
  -e "s|@SHA256_X86_64_APPLE_DARWIN@|$(sum_for x86_64-apple-darwin)|g" \
  -e "s|@SHA256_AARCH64_UNKNOWN_LINUX_MUSL@|$(sum_for aarch64-unknown-linux-musl)|g" \
  -e "s|@SHA256_X86_64_UNKNOWN_LINUX_MUSL@|$(sum_for x86_64-unknown-linux-musl)|g" \
  "$TEMPLATE" > "$OUT"
# A placeholder this script does not fill, such as one misspelled in a template, is refused the same way.
if grep -q '@[A-Z0-9_]*@' "$OUT"; then echo "render.sh: unfilled placeholder in $OUT" >&2; exit 1; fi
chmod 755 "$OUT"
