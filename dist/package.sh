#!/bin/sh
# Packages built binaries into the release archives: dist/package.sh VERSION BINARIES_DIR OUT_DIR.
# BINARIES_DIR/pandra-<triple>/pandra must exist for each target.
set -eu
VERSION=$1
BIN=$2
OUT=$3
TARGETS="x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin"
root="$(cd "$(dirname "$0")/.." && pwd)"
mkdir -p "$OUT"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
for triple in $TARGETS; do
  dir="$stage/pandra-$triple"
  mkdir -p "$dir"
  install -m 0755 "$BIN/pandra-$triple/pandra" "$dir/pandra"
  install -m 0644 "$root/LICENSE" "$dir/LICENSE"
  install -m 0644 "$root/README.md" "$dir/README.md"
  tar -czf "$OUT/pandra-$triple.tar.gz" -C "$stage" "pandra-$triple"
done
# The four archives by name, so a file left in OUT_DIR by an earlier run gets no line.
(cd "$OUT" && for triple in $TARGETS; do sha256sum "pandra-$triple.tar.gz"; done > sha256.sum)
{
  echo "New to Pandra? Start with the [Quickstart](https://pandra.io/quickstart), and find the rest of the documentation at [pandra.io](https://pandra.io)."
  echo
  echo "Install or update (the script checks the archive's SHA-256 and installs into ~/.local/bin):"
  echo
  echo "    curl -fsSL https://pandra.io/$VERSION/install.sh | sh"
  echo
  echo "Container image: \`ghcr.io/pandra-io/pandra:$VERSION\`. The \`*.schema.json\` assets are the JSON Schemas of the files Pandra reads, such as \`pandra.toml\` and \`config.toml\`. \`pandra schema\` lists every schema this version embeds, and \`pandra schema NAME\` prints one."
  echo
  echo "Verify an archive: \`gh attestation verify pandra-<target>.tar.gz --repo pandra-io/pandra --signer-workflow pandra-io/pandra/.github/workflows/release.yml --source-ref refs/tags/v$VERSION\`."
  echo
  echo "SHA-256:"
  echo
  echo '```'
  cat "$OUT/sha256.sum"
  echo '```'
} > "$OUT/notes.md"
