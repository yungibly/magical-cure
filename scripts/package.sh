#!/usr/bin/env bash
# Packs a release build into dist/cure-VERSION-TARGET.tar.gz, then unpacks it
# again and tries what came out.
#   package.sh TARGET
set -euo pipefail

target="${1:?usage: package.sh TARGET}"
root="$(cd "$(dirname "$0")/.." && pwd)"
version="$("$root/scripts/version.sh")"
name="cure-$version-$target"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/in/$name" "$work/out" "$root/dist"
cp "${CARGO_TARGET_DIR:-$root/target}/$target/release/cure" \
  "$root/README.md" "$work/in/$name/"
tar -C "$work/in" -czf "$root/dist/$name.tar.gz" "$name"

tar -C "$work/out" -xzf "$root/dist/$name.tar.gz"
cure="$work/out/$name/cure"
[ "$("$cure" --version)" = "cure $version" ]
"$cure" help | grep "cure sweep" > /dev/null
if command -v git >/dev/null 2>&1; then
  home="$work/home"
  repo="$home/shop"
  wt="$home/done"
  mkdir -p "$repo"
  GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -C "$repo" init -q -b main
  GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -C "$repo" \
    -c user.name=t -c user.email=t@example.test -c commit.gpgsign=false \
    commit -q --allow-empty -m init
  GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -C "$repo" worktree add -q -b feat "$wt"
  out="$(HOME="$home" XDG_STATE_HOME="$home/state" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 "$cure" ls --json "$repo")"
  printf '%s\n' "$out" | grep '"done"' > /dev/null
fi
echo "dist/$name.tar.gz"
