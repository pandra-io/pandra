# The base image

A VM run's root disk is built from an OCI image, and this directory builds the default one, `ghcr.io/<owner>/vm-base`: Debian stable for `linux/arm64` with the OpenSSH server and socat that the host reaches the guest through, the tools agents use, and the user `agent`.

| File | What it holds |
|---|---|
| `Dockerfile` | The image |
| `check-image` | The check of a built image, run as root inside it: `check-image NODE_VERSION` prints `check-image: ok` or the first thing that failed |
| `check-layers` | The check of every layer of a local image, run on the host with a Docker CLI whose `docker image save` takes `--platform`: `check-layers IMAGE` prints `check-layers: ok`, or each layer that holds an SSH host key |

## What the image holds

- Debian 13 (`debian:trixie-slim`, the `linux/arm64` image pinned by digest; tag and digest of 2026-11-25).
- From Debian's packages: `ca-certificates`, `curl`, `git`, `ripgrep`, `sudo`, `bubblewrap`, `socat`, `openssh-server`, `procps`, `less`, and `libatomic1`, which Node's arm64 build links. `openssh-client` and `openssh-sftp-server` come as dependencies.
- Node (the active LTS line), uv and uvx, and gh, in `/usr/local/bin`, with their licenses in `/usr/local/share/doc/node`, `uv`, and `gh` (Node's covers the dependencies it bundles), and one CPython that uv installs in `/usr/local/share/uv/python`, where every user's `uv` finds it without a download.
- The user `agent`, UID and GID 1000, with `/home/agent`, `/bin/bash`, and `sudo` without a password. Process 1 rewrites the IDs to the host user's.
- Two layers: Debian's, and one that holds everything the Dockerfile adds. A rebuild changes every step after `FROM`, since apt installs the packages of the day, so more layers would only mean more downloads.
- The label `io.pandra.vm-base=1`. The image sets no `USER`, `ENTRYPOINT`, `CMD`, or `WORKDIR` of its own, and keeps Debian's `CMD ["bash"]`: Pandra uses none of them.

Three properties of the image are what the guest's SSH server relies on. `check-layers` checks the first in every layer, `check-image` checks the first in the merged file system and the second, and nothing checks the third:

- No host key in any layer. The `openssh-server` package writes host keys when it is installed, and the Dockerfile removes them, since a key in a public image would be every user's. The host makes one per run.
- `agent`'s account stays unlocked: its password field is `*`, so no password is valid. The guest's sshd runs with `UsePAM no`, and then refuses every key of a locked account (`!`, what `useradd` writes without `--password`).
- No service runs: process 1 is Pandra, so the `ssh.service` links the package leaves are never read. Process 1 mounts a tmpfs on `/run`, which hides the `/run/sshd` the package leaves, and makes `/run/sshd` there before it starts socat.

`check-image` logs in as `agent` through the image's `sshd -i` with the server configuration of `pandra_guest::sshd_config("agent")` in `crates/pandra-guest/src/boot.rs`, copied into the script but for the paths of `HostKey` and `AuthorizedKeysFile`. When that function's text changes, copy it into `check-image` again.

## Build and check it

Build on an arm64 host, or on x86-64 with arm64 emulation. To register the emulation once, with the image `tonistiigi/binfmt:qemu-v10.2.3` pinned by digest, since it runs privileged:

```sh
docker run --privileged --rm tonistiigi/binfmt@sha256:400a4873b838d1b89194d982c45e5fb3cda4593fbfd7e08a02e76b03b21166f0 --install arm64
```

To build the image and check it:

```sh
docker buildx build --platform linux/arm64 --load -t vm-base:local vm/base
docker run --rm --platform linux/arm64 -v "$PWD/vm/base/check-image:/check-image:ro" vm-base:local sh /check-image "$(sed -n 's/^ARG NODE_VERSION=//p' vm/base/Dockerfile)"
```

BuildKit downloads Node, uv, uv's license, gh, and Python with `ADD --checksum`, which refuses a file whose SHA-256 differs from the Dockerfile's, in a stage the later steps only mount, so no archive stays in a layer. `uv python install` reads Python's archive as its mirror and checks it again against the digest built into the pinned uv. Debian's packages come from the apt sources of the pinned image.

## Publish it

The image is the package `vm-base` of the repository owner's namespace on ghcr.io, tagged with its build date and never `latest`. Its label `org.opencontainers.image.source` names `https://github.com/pandra-io/pandra`, as the kernel's packages' label does. `vm/base/PIN` names it by digest, and its line is written only after `check-layers` and `check-image` passed on the pushed digest.

To publish, log in to ghcr.io as [the kernel's README](../kernel/README.md#publish-it) says, and run these commands from the repository's root:

```sh
repository=$(sed -n 's/^repository = "\(.*\)"$/\1/p' Cargo.toml) &&
owner=$(printf '%s' "$repository" | cut -d/ -f4 | tr '[:upper:]' '[:lower:]') &&
image=ghcr.io/$owner/vm-base &&
tag=$(date -u +%Y.%m.%d) &&
docker buildx build --platform linux/arm64 --provenance=false --sbom=false \
  --label org.opencontainers.image.source=https://github.com/pandra-io/pandra --load -t "$image:$tag" vm/base &&
docker push "$image:$tag"
```

The block pushes only when the build succeeded, so a failed build never pushes an older local image under the tag. Once it succeeded, check what was pushed rather than the local build: remove the local image, pull the pushed digest, check its layers, and run `check-image` in it:

```sh
digest=$(docker buildx imagetools inspect "$image:$tag" --format '{{ .Manifest.Digest }}') &&
printf '%s' "$digest" | grep -Eqx 'sha256:[0-9a-f]{64}' &&
docker rmi "$image:$tag" &&
docker pull --platform linux/arm64 "$image@$digest" &&
vm/base/check-layers "$image@$digest" &&
docker run --rm --platform linux/arm64 -v "$PWD/vm/base/check-image:/check-image:ro" "$image@$digest" \
  sh /check-image "$(sed -n 's/^ARG NODE_VERSION=//p' vm/base/Dockerfile)" &&
echo "$image@$digest" > vm/base/PIN
```

The block writes `vm/base/PIN` only when every command before it succeeded, so both checks printed `ok`.

A failed check leaves a pushed image under a date tag that no `PIN` names, which anyone can pull by its digest once the package is public: delete that version in the package's settings on GitHub before the package is made public.

## Update a pin

Each pin is an `ARG` at the top of the Dockerfile, or its `FROM`, and changes only by a commit:

| Pin | Where the new value comes from |
|---|---|
| `FROM` | The `linux/arm64` manifest's digest that `docker buildx imagetools inspect debian:trixie-slim` lists |
| `NODE_VERSION`, `NODE_SHA256` | The first entry of <https://nodejs.org/dist/index.json> whose `lts` is not `false`, and the line for `node-v<version>-linux-arm64.tar.gz` in `https://nodejs.org/dist/v<version>/SHASUMS256.txt` |
| `UV_VERSION`, `UV_SHA256`, `UV_LICENSE_SHA256` | The newest release of `astral-sh/uv`, its asset `uv-aarch64-unknown-linux-gnu.tar.gz.sha256`, and the `sha256sum` of `LICENSE-MIT` at that tag (`https://raw.githubusercontent.com/astral-sh/uv/<version>/LICENSE-MIT`) |
| `GH_VERSION`, `GH_SHA256` | The newest release of `cli/cli`, and the line for `gh_<version>_linux_arm64.tar.gz` in its `gh_<version>_checksums.txt` |
| `PYTHON_VERSION`, `PYTHON_BUILD`, `PYTHON_SHA256` | The newest stable CPython for `aarch64-unknown-linux-gnu` in `crates/uv-python-managed/download-metadata.json` of uv at `UV_VERSION`, the release of `python-build-standalone` in its `url`, and its `sha256`; move them with `UV_VERSION`, since uv installs only the builds it knows |
| `moby/buildkit` in `.github/workflows/release.yml` and `.github/workflows/publish.yml` | The multi-platform index's digest that `docker buildx imagetools inspect moby/buildkit:buildx-stable-1` prints, the same in both files; the release's push of the guest's image and the publish of the container image run this builder |
| `tonistiigi/binfmt` above | The multi-platform index's digest that `docker buildx imagetools inspect tonistiigi/binfmt:<its newest qemu-v* tag>` prints |
