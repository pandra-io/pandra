#!/bin/sh
# Usage: fetch.sh URL SHA256 FILE
# Downloads URL to FILE and stops unless the file has the pinned SHA-256.
set -eu
curl --fail --silent --show-error --location --retry 8 --retry-delay 15 --retry-all-errors --output "$3" "$1"
# shasum, since macOS's own sha256sum cannot check a list.
printf '%s  %s\n' "$2" "$3" | shasum --algorithm 256 --check --strict
