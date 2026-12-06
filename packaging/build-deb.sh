#!/usr/bin/env bash
set -euo pipefail

package="${1:?package name}"
version="${2:?version}"
binary="${3:?binary path}"
desktop="${4:?desktop file}"
icon="${5:?icon path}"
output="${6:?output .deb path}"
extra_binary="${7:-}"

epoch="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || printf '0')}"
if ! printf '%s' "$epoch" | grep -Eq '^[0-9]+$'; then
  echo "SOURCE_DATE_EPOCH must be a Unix timestamp, got: $epoch" >&2
  exit 1
fi
export SOURCE_DATE_EPOCH="$epoch"
export TZ=UTC

root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT
chmod 0755 "$root"

install -d "$root/DEBIAN" \
  "$root/usr/bin" \
  "$root/usr/share/applications" \
  "$root/usr/share/icons/hicolor/256x256/apps" \
  "$root/usr/share/doc/$package"

install -m 0755 "$binary" "$root/usr/bin/$package"
if [ -n "$extra_binary" ]; then
  install -m 0755 "$extra_binary" "$root/usr/bin/$(basename "$extra_binary")"
fi
install -m 0644 "$desktop" "$root/usr/share/applications/$package.desktop"
install -m 0644 "$icon" "$root/usr/share/icons/hicolor/256x256/apps/$package.png"
install -m 0644 LICENSE "$root/usr/share/doc/$package/copyright"

cat > "$root/DEBIAN/control" <<CONTROL
Package: $package
Version: $version
Section: graphics
Priority: optional
Architecture: amd64
Maintainer: Aureus K'Tharr <space-bear-taur@proton.me>
Depends: libc6, libxkbcommon0, libwayland-client0, libx11-6, libxcursor1, libxrandr2, libxi6, libgl1
Description: $package desktop application
 A completely local, pure-Rust desktop application.
CONTROL

# Normalize every archive member so repeated builds from the same commit
# produce the same package bytes.
find "$root" -exec touch -h -d "@${epoch}" {} +

dpkg-deb --build --root-owner-group "$root" "$output" >/dev/null
