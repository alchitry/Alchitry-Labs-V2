#!/usr/bin/env bash
set -euo pipefail

REMOTE_DIR="~/builds/alchitry-labs"

# Sync source only; keep macOS's target/ intact for fast incremental Rust builds
rsync -az --delete \
  --exclude '/target' \
  --exclude '/.git' \
  ./ "mac-mini:${REMOTE_DIR}/"

ssh mac-mini "cd ${REMOTE_DIR} && $*"