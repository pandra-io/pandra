# The official minimal image: the static Linux binary and nothing else.
# Build context: a directory with linux/amd64/pandra and linux/arm64/pandra taken from the release archives.
FROM scratch
ARG TARGETARCH
ARG VERSION
ARG REVISION
COPY linux/${TARGETARCH}/pandra /pandra
LABEL org.opencontainers.image.source="https://github.com/pandra-io/pandra" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.title="pandra" \
      org.opencontainers.image.description="Declarative, portable, and reproducible AI agents"
ENTRYPOINT ["/pandra"]
