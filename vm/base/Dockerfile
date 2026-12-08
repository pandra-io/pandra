# The base image of a Pandra VM: Debian stable with the OpenSSH server and socat that the host
# reaches the guest through, the common tools, and the user `agent`. vm/base/README.md says how
# each pin below is updated.

# The versions and SHA-256 of what is downloaded, each moved only by a commit.
ARG NODE_VERSION=26.13.1
ARG NODE_SHA256=80a330b35415382878df18d41afbd106ea89bfb3be0087d6608e289a14c5cc7d
ARG UV_VERSION=0.13.10
ARG UV_SHA256=14590f644805a6234ffe071154340669e38137f38e60aa9629690119704107d2
ARG UV_LICENSE_SHA256=860e3d7a86b84e6a7012c7a635fc64df475cebc6cce34dfeb73a5982ec58176c
ARG GH_VERSION=2.105.0
ARG GH_SHA256=b1278c75107423d818f1937fd92cafc9e5e9b606631568f68d7fb816f5885a02
ARG PYTHON_VERSION=3.15.2
ARG PYTHON_BUILD=20261124
ARG PYTHON_SHA256=dac9832fe240524c092015b99ed76fcef1a32a096d744fcb39eafa980d1a0ffa

# Every download is fetched by BuildKit and checked against its SHA-256 before a step reads it;
# this stage is only mounted, so no archive stays in a layer of the image.
FROM scratch AS downloads
ARG NODE_VERSION
ARG NODE_SHA256
ARG UV_VERSION
ARG UV_SHA256
ARG UV_LICENSE_SHA256
ARG GH_VERSION
ARG GH_SHA256
ARG PYTHON_VERSION
ARG PYTHON_BUILD
ARG PYTHON_SHA256
ADD --checksum=sha256:${NODE_SHA256} https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-arm64.tar.gz /node.tar.gz
ADD --checksum=sha256:${UV_SHA256} https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-aarch64-unknown-linux-gnu.tar.gz /uv.tar.gz
# uv's archive holds no license; uv is MIT or Apache-2.0, and the image carries it under MIT.
ADD --checksum=sha256:${UV_LICENSE_SHA256} https://raw.githubusercontent.com/astral-sh/uv/${UV_VERSION}/LICENSE-MIT /uv-LICENSE
ADD --checksum=sha256:${GH_SHA256} https://github.com/cli/cli/releases/download/v${GH_VERSION}/gh_${GH_VERSION}_linux_arm64.tar.gz /gh.tar.gz
# The pinned uv reads this archive as its mirror; its SHA-256 is the one uv's download metadata gives.
ADD --checksum=sha256:${PYTHON_SHA256} https://github.com/astral-sh/python-build-standalone/releases/download/${PYTHON_BUILD}/cpython-${PYTHON_VERSION}%2B${PYTHON_BUILD}-aarch64-unknown-linux-gnu-install_only_stripped.tar.gz /python/${PYTHON_BUILD}/cpython-${PYTHON_VERSION}+${PYTHON_BUILD}-aarch64-unknown-linux-gnu-install_only_stripped.tar.gz

# Debian 13 (trixie), the linux/arm64 image.
FROM debian:trixie-slim@sha256:65d15c0ac2dd6639a130a05ffaf36b9d60697ef8d07125d79aecaaa9871bc97b
ARG NODE_VERSION
ARG PYTHON_VERSION

# One step, so the image is Debian's layer and one more: a rebuild changes every step after
# FROM anyway, since apt installs the packages of the day, so more layers would only add
# downloads. ENV makes no layer.
#
# Node's arm64 build links libatomic1. The openssh-server package's postinst writes host keys,
# which would be every user's in a public image: the host makes one per run. Nothing in the guest
# reads the ssh.service links it leaves.
#
# The licenses of Node (which also covers its bundled dependencies), uv, and gh go to
# /usr/local/share/doc, since the image redistributes the three.
#
# `*` keeps the account unlocked: the guest's sshd runs with `UsePAM no` and refuses every key of
# a locked account (`!`, what useradd writes without --password).
ENV UV_PYTHON_INSTALL_DIR=/usr/local/share/uv/python
RUN --mount=type=bind,from=downloads,target=/downloads \
    apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git ripgrep sudo bubblewrap socat openssh-server procps less libatomic1 \
    && rm -f /etc/ssh/ssh_host_* \
    && rm -rf /var/lib/apt/lists/* \
    && tar -xzf /downloads/node.tar.gz -C /usr/local --strip-components=1 --no-same-owner \
        --exclude="node-v${NODE_VERSION}-linux-arm64/CHANGELOG.md" \
        --exclude="node-v${NODE_VERSION}-linux-arm64/README.md" \
        --exclude="node-v${NODE_VERSION}-linux-arm64/LICENSE" \
    && mkdir -p /usr/local/share/doc/node /usr/local/share/doc/uv /usr/local/share/doc/gh \
    && tar -xzf /downloads/node.tar.gz -C /usr/local/share/doc/node --strip-components=1 --no-same-owner \
        "node-v${NODE_VERSION}-linux-arm64/LICENSE" \
    && install -m 0644 /downloads/uv-LICENSE /usr/local/share/doc/uv/LICENSE \
    && tar -xzf /downloads/uv.tar.gz -C /usr/local/bin --strip-components=1 --no-same-owner \
        uv-aarch64-unknown-linux-gnu/uv uv-aarch64-unknown-linux-gnu/uvx \
    && tar -xzf /downloads/gh.tar.gz -C /usr/local --strip-components=1 --no-same-owner \
        --wildcards '*/bin/gh' \
    && tar -xzf /downloads/gh.tar.gz -C /usr/local/share/doc/gh --strip-components=1 --no-same-owner \
        --wildcards '*/LICENSE' \
    && uv python install --no-cache --no-bin --mirror file:///downloads/python "${PYTHON_VERSION}" \
    && chmod -R a+rX /usr/local/share/uv \
    && groupadd --gid 1000 agent \
    && useradd --uid 1000 --gid 1000 --create-home --home-dir /home/agent --shell /bin/bash --password '*' agent \
    && echo 'agent ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/agent \
    && chmod 0440 /etc/sudoers.d/agent

LABEL io.pandra.vm-base="1"
