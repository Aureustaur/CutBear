#!/usr/bin/env bash
set -euo pipefail

artifact="${1:?usage: package-linux.sh ARTIFACT [SOURCE_DATE_EPOCH]}"
epoch="${2:-${SOURCE_DATE_EPOCH:-}}"
if [ -z "$epoch" ]; then
  epoch="$(git log -1 --format=%ct)"
fi
if ! printf '%s' "$epoch" | grep -Eq '^[0-9]+$'; then
  echo "SOURCE_DATE_EPOCH must be a Unix timestamp, got: $epoch" >&2
  exit 1
fi

version="${GITHUB_REF_NAME:-v0.0.0}"
version="${version#v}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

if [ ! -f "target/release/cutbear" ] || [ ! -f "target/release/cutbear-cli" ]; then
  echo "release binaries are missing; run cargo build --release --locked first" >&2
  exit 1
fi
if [ ! -f "assets/cutbear-logo.svg" ] || [ ! -f "assets/cutbear-icon.svg" ] || [ ! -f "assets/cutbear-icon-1024.png" ]; then
  echo "release artwork is missing" >&2
  exit 1
fi

export SOURCE_DATE_EPOCH="$epoch"
export TZ=UTC
umask 022

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/cutbear/assets" release

cp target/release/cutbear target/release/cutbear-cli "$stage/cutbear/"
cp README.md LICENSE "$stage/cutbear/"
cp assets/cutbear-logo.svg assets/cutbear-icon.svg "$stage/cutbear/assets/"
chmod 0755 "$stage/cutbear/cutbear" "$stage/cutbear/cutbear-cli"
chmod 0644 "$stage/cutbear/README.md" "$stage/cutbear/LICENSE" \
  "$stage/cutbear/assets/cutbear-logo.svg" "$stage/cutbear/assets/cutbear-icon.svg"

tar --sort=name \
  --mtime="@${epoch}" \
  --owner=0 --group=0 --numeric-owner \
  --format=gnu \
  -C "$stage" -cf - cutbear \
  | gzip -n -9 > "release/${artifact}"

bash packaging/build-deb.sh cutbear "$version" \
  target/release/cutbear packaging/cutbear.desktop \
  assets/cutbear-icon-1024.png "release/cutbear_${version}_amd64.deb" \
  target/release/cutbear-cli

echo "Packaged release/${artifact} and release/cutbear_${version}_amd64.deb"
