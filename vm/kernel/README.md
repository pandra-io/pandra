# The guest kernel

A VM run boots this kernel: Linux from kernel.org, unmodified, built for arm64 as an uncompressed `Image` with every driver built in and no modules. Its requirements, each with its reason, are the rows of [`check-config`](check-config), the one place they are written.

| File | What it holds |
|---|---|
| `VERSION` | The kernel's version and the SHA-256 of `linux-<version>.tar.xz` |
| `config-arm64` | The whole configuration, which the build copies to `.config` |
| `build.sh` | The build: `build.sh OUT_DIR` |
| `check-config` | The requirements: `check-config FILE` prints each one a configuration fails and exits 1 |

## Build it

`build.sh` needs `docker`, `curl`, and `sha256sum` on the host, which can be x86-64 or arm64. To build the kernel into a new directory `$out`, which the publish commands below read:

```sh
out=$(mktemp -d)
vm/kernel/build.sh "$out"
```

The script downloads the source archive unless `$out` already has it, checks it against `VERSION`, and builds in the container `BUILD_IMAGE` (Debian stable, pinned by the digest of its multi-platform index) with Debian's `gcc-aarch64-linux-gnu`. It then checks the `Image`'s arm64 magic and runs `check-config` on the built configuration. `$out` then holds `Image`, `config`, `COPYING`, and `linux-<version>.tar.xz`. The build needs no package beyond the list in `build.sh`.

The build of 6.18.65 gave an `Image` of 23,138,816 bytes and took 822 seconds of wall time on 4 cores, beside other builds on the same machine.

## Publish it

The kernel is two packages of the repository owner's namespace on ghcr.io, each a `linux/arm64` image `FROM scratch` built with [`vm/artifact.Dockerfile`](../artifact.Dockerfile), whose one layer holds a directory's files:

- `vm-kernel-source` holds `linux-<version>.tar.xz` as downloaded, `config`, `build.sh`, `check-config`, and `COPYING`: the corresponding source of the binary.
- `vm-kernel` holds the one file `Image`, and its label `io.pandra.vm-kernel.source` names the source's image by digest, so wherever the kernel is public its source is public beside it.

Both are tagged `<version>-<n>`, where `<n>` counts the pushes of that version from 1. The move to `ghcr.io/pandra-io` kept the tag `6.18.65-2` of the earlier namespace, so the next push of 6.18.65 is `6.18.65-3`. `vm/kernel/PIN` names the kernel's image by digest, the reference Pandra pulls. Both carry the label `org.opencontainers.image.source=https://github.com/pandra-io/pandra`, the URL of Pandra's public repository.

To publish the build in `$out`, in the same shell, log in to ghcr.io with a token that can write packages (`gh auth refresh -s write:packages`, then `gh auth token | docker login ghcr.io -u <your GitHub user> --password-stdin`). Then, from the repository's root, set `n` to the number of this push of the version (1 for the first) and push the source. Each block below runs its commands with `&&`, so a failed build stops the block before its push, and a failed lookup of a digest, or a digest of another form, stops it before it writes anything. Run a block only after the one before it succeeded:

```sh
n=1 &&
repository=$(sed -n 's/^repository = "\(.*\)"$/\1/p' Cargo.toml) &&
owner=$(printf '%s' "$repository" | cut -d/ -f4 | tr '[:upper:]' '[:lower:]') &&
version=$(sed -n 's/^version=//p' vm/kernel/VERSION) &&
tag=$version-$n &&
work=$(mktemp -d) &&
mkdir "$work/kernel" "$work/source" &&
cp "$out/Image" "$work/kernel/" &&
cp "$out/linux-$version.tar.xz" "$out/config" "$out/COPYING" vm/kernel/build.sh vm/kernel/check-config "$work/source/" &&
docker buildx build --platform linux/arm64 -f vm/artifact.Dockerfile --provenance=false --sbom=false \
  --label org.opencontainers.image.source=https://github.com/pandra-io/pandra --label org.opencontainers.image.licenses=GPL-2.0-only \
  --load -t "ghcr.io/$owner/vm-kernel-source:$tag" "$work/source" &&
docker push "ghcr.io/$owner/vm-kernel-source:$tag"
```

Then push the kernel, with the source's reference by digest in its label:

```sh
source_digest=$(docker buildx imagetools inspect "ghcr.io/$owner/vm-kernel-source:$tag" --format '{{ .Manifest.Digest }}') &&
printf '%s' "$source_digest" | grep -Eqx 'sha256:[0-9a-f]{64}' &&
docker buildx build --platform linux/arm64 -f vm/artifact.Dockerfile --provenance=false --sbom=false \
  --label org.opencontainers.image.source=https://github.com/pandra-io/pandra --label org.opencontainers.image.licenses=GPL-2.0-only \
  --label "io.pandra.vm-kernel.source=ghcr.io/$owner/vm-kernel-source@$source_digest" \
  --load -t "ghcr.io/$owner/vm-kernel:$tag" "$work/kernel" &&
docker push "ghcr.io/$owner/vm-kernel:$tag" &&
rm -r "$work"
```

Then write `vm/kernel/PIN` from the pushed kernel:

```sh
kernel_digest=$(docker buildx imagetools inspect "ghcr.io/$owner/vm-kernel:$tag" --format '{{ .Manifest.Digest }}') &&
printf '%s' "$kernel_digest" | grep -Eqx 'sha256:[0-9a-f]{64}' &&
printf 'version=%s\nimage=ghcr.io/%s/vm-kernel@%s\n' "$version" "$owner" "$kernel_digest" > vm/kernel/PIN
```

`docker buildx imagetools inspect "ghcr.io/$owner/vm-kernel:$tag" --format '{{ json .Image.Config.Labels }}'` shows the source's reference.

## Update it

To move to a newer kernel, change `version` and `sha256` in `VERSION` (the next section says where both come from) and run `build.sh`. When `make olddefconfig` changed the configuration, `$out/config` differs from `config-arm64`: check that `check-config` still passes and copy `$out/config` over `config-arm64`. Then publish the build as above.

To move the build container to a newer Debian, set `BUILD_IMAGE` in `build.sh` to the multi-platform index's digest that `docker buildx imagetools inspect debian:trixie-slim` prints.

## Where the version and the configuration come from

The version is the highest `version` among the entries with `"moniker": "longterm"` in <https://www.kernel.org/releases.json>. Its SHA-256 is the line for `linux-<version>.tar.xz` in `https://cdn.kernel.org/pub/linux/kernel/v<major>.x/sha256sums.asc`, which must match the `sha256sum` of `https://cdn.kernel.org/pub/linux/kernel/v<major>.x/linux-<version>.tar.xz`.

`config-arm64` was made once from `defconfig`, cut down, by these commands in the unpacked source tree inside `BUILD_IMAGE`, with `build.sh`'s packages installed:

1. `make ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- defconfig`
2. `scripts/config --disable` for `MODULES`, `VSOCKETS_LOOPBACK`, `KEXEC`, `KEXEC_FILE`, `HIBERNATION`, `SUSPEND`, `NETFILTER`, `WLAN`, `WIRELESS`, `BT`, `SOUND`, `DRM`, `FB`, `USB_SUPPORT`, `MMC`, `MTD`, `NFS_FS`, `NFSD`, `CIFS`, `BTRFS_FS`, `XFS_FS`, `F2FS_FS`, `MD`, `SCSI`, `ATA`, `NVME_CORE`, `ETHERNET`, `KVM`, `VIRTUALIZATION`, `DEBUG_INFO`, and each system-on-chip platform of `arch/arm64/Kconfig.platforms` that `defconfig` turns on; then `scripts/config --enable DEBUG_INFO_NONE`.
3. `scripts/config --enable` for every option that `check-config` requires to be `=y`, `scripts/config --set-str LSM landlock`, and `scripts/config --disable HZ_250 --enable HZ_1000`.
4. `make ARCH=arm64 CROSS_COMPILE=aarch64-linux-gnu- olddefconfig`, then `check-config .config`. When a row fails, the option depends on one that step 2 turned off: enable that one, found in the option's `Kconfig`, and repeat this step.
5. Copy `.config` to `vm/kernel/config-arm64`.

The list of step 2 keeps the kernel small and is no contract: the contract is `check-config` and a kernel that boots in a VM. An option the version does not have is skipped.
