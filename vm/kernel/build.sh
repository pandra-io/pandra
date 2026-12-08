#!/bin/sh
# Builds the guest kernel for arm64 in a pinned container, on an x86-64 or arm64 host.
# Usage: build.sh OUT_DIR
# OUT_DIR then holds Image, config, COPYING, and linux-<version>.tar.xz.
set -eu

# Debian stable's multi-platform index, so the same build runs on either host.
BUILD_IMAGE=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

[ "$#" -eq 1 ] || { echo "usage: build.sh OUT_DIR" >&2; exit 2; }
for tool in docker curl sha256sum; do
    command -v "$tool" >/dev/null 2>&1 || { echo "build.sh: $tool is not installed" >&2; exit 1; }
done

here=$(cd "$(dirname "$0")" && pwd)
version=$(sed -n 's/^version=//p' "$here/VERSION")
sha256=$(sed -n 's/^sha256=//p' "$here/VERSION")
if [ -z "$version" ] || [ -z "$sha256" ]; then
    echo "build.sh: VERSION lacks version or sha256" >&2
    exit 1
fi
mkdir -p "$1"
out=$(cd "$1" && pwd)

major=${version%%.*}
archive=linux-$version.tar.xz
if [ ! -e "$out/$archive" ]; then
    curl --fail --silent --show-error --location --retry 8 --retry-delay 15 --retry-all-errors \
        --output "$out/$archive" "https://cdn.kernel.org/pub/linux/kernel/v$major.x/$archive"
fi
if ! echo "$sha256  $out/$archive" | sha256sum --check --strict; then
    rm -f "$out/$archive"
    exit 1
fi

docker run --rm -v "$here:/kernel:ro" -v "$out:/out" -e ARCHIVE="$archive" "$BUILD_IMAGE" sh -eu -c '
    apt-get update
    apt-get install -y --no-install-recommends build-essential gcc-aarch64-linux-gnu bc bison flex libssl-dev libelf-dev xz-utils perl python3
    mkdir /build
    tar -xJf "/out/$ARCHIVE" -C /build --strip-components=1
    cd /build
    cp /kernel/config-arm64 .config
    make ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- olddefconfig
    make ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- -j"$(nproc)" \
        KBUILD_BUILD_TIMESTAMP="Thu Jan  1 00:00:00 UTC 2026" KBUILD_BUILD_USER=pandra KBUILD_BUILD_HOST=pandra Image
    cp arch/arm64/boot/Image /out/Image
    cp .config /out/config
    cp COPYING /out/COPYING
    owner=$(stat -c %u:%g /out)
    chown "$owner" /out/Image /out/config /out/COPYING
'

# The magic Virtualization.framework checks at offset 0x38 of an arm64 Image.
magic=$(dd if="$out/Image" bs=1 skip=56 count=4 2>/dev/null)
[ "$magic" = "ARMd" ] || { echo "build.sh: $out/Image is no arm64 Image" >&2; exit 1; }
"$here/check-config" "$out/config"
