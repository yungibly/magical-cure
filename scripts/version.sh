#!/usr/bin/env bash
# Prints the version in Cargo.toml.
set -euo pipefail
awk -F'"' '/^version[[:space:]]*=[[:space:]]*"/ { print $2; found=1; exit } END { if (!found) exit 1 }' \
  "$(dirname "$0")/../Cargo.toml"
