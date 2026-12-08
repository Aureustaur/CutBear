#!/usr/bin/env bash
set -euo pipefail

current="$(sed -n 's/.*tag = "\(editor-core-v[^"]*\)".*/\1/p' Cargo.toml | head -n 1)"
if [ -z "$current" ]; then
  echo "Could not find an editor-core-v* pin in Cargo.toml." >&2
  exit 2
fi

latest="$(git ls-remote --tags --refs https://github.com/Aureustaur/ImageBear.git 'editor-core-v*' \
  | sed 's#.*refs/tags/##' \
  | sort -V \
  | tail -n 1)"
if [ -z "$latest" ]; then
  echo "Could not list editor-core tags from ImageBear." >&2
  exit 2
fi

printf 'current=%s\nlatest=%s\n' "$current" "$latest"
if [ "$current" != "$latest" ]; then
  exit 10
fi
