#!/usr/bin/env bash
# Install this checkout as the CutBear desktop app for the current user.
#
# Nothing is written outside $CUTBEAR_PREFIX (default ~/.local) and
# $XDG_DATA_HOME, so no root is needed. Run it after a build to refresh the
# installed app, or with --watch to reinstall every time a new build lands.
set -euo pipefail

root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
prefix="${CUTBEAR_PREFIX:-$HOME/.local}"
data="${XDG_DATA_HOME:-$prefix/share}"
profile="release"
build=1
watch=0

usage() {
  cat <<'USAGE'
Usage: scripts/install-local.sh [--debug] [--no-build] [--watch]

Installs this checkout for the current user:
  $CUTBEAR_PREFIX/bin/cutbear                      (default ~/.local/bin)
  $XDG_DATA_HOME/applications/cutbear.desktop      (default ~/.local/share)
  $XDG_DATA_HOME/icons/hicolor/.../cutbear.{svg,png}

  --debug     install the debug build instead of the release build
  --no-build  install the binary that is already built
  --watch     after installing, reinstall on every new build until Ctrl-C
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --debug) profile="debug" ;;
    --no-build) build=0 ;;
    --watch) watch=1 ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "cutbear: unknown option $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

target_dir="$root/target/$profile"
binary="$target_dir/cutbear"

if [ "$build" -eq 1 ]; then
  if [ "$profile" = "release" ]; then
    cargo build --offline --release --manifest-path "$root/Cargo.toml"
  else
    cargo build --offline --manifest-path "$root/Cargo.toml"
  fi
fi
if [ ! -x "$binary" ]; then
  echo "cutbear: no $profile binary at $binary; run again without --no-build" >&2
  exit 1
fi
if [ "$build" -eq 0 ]; then
  # --no-build must never reinstall an executable that predates the
  # checkout's Rust sources; that is how a desktop launcher ends up showing
  # an older UI after a successful build.
  newer_source=$(find "$root" \
    -path "$root/target" -prune -o \
    -path "$root/.git" -prune -o \
    -type f \( -name '*.rs' -o -name Cargo.toml -o -name Cargo.lock -o -name build.rs \) \
    -newer "$binary" -print -quit 2>/dev/null)
  if [ -n "$newer_source" ]; then
    echo "cutbear: $binary is older than ${newer_source#"$root/"}" >&2
    echo "cutbear: run without --no-build to rebuild before installing" >&2
    exit 1
  fi
fi

# Replace the installed binary in one rename, so a running window keeps its
# own inode and a half-copied file is never left in place.
install_binary() {
  install -D -m 0755 "$binary" "$prefix/bin/cutbear.new"
  mv -f "$prefix/bin/cutbear.new" "$prefix/bin/cutbear"
}

install_desktop_entry() {
  install -d \
    "$data/applications" \
    "$data/icons/hicolor/scalable/apps" \
    "$data/icons/hicolor/1024x1024/apps"
  sed -e "s|^Exec=cutbear|Exec=$prefix/bin/cutbear|" \
    -e "s|^TryExec=cutbear|TryExec=$prefix/bin/cutbear|" \
    "$root/packaging/cutbear.desktop" >"$data/applications/cutbear.desktop"
  chmod 0644 "$data/applications/cutbear.desktop"
  install -m 0644 "$root/assets/cutbear-icon.svg" \
    "$data/icons/hicolor/scalable/apps/cutbear.svg"
  install -m 0644 "$root/assets/cutbear-icon-1024.png" \
    "$data/icons/hicolor/1024x1024/apps/cutbear.png"
  if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data/applications" >/dev/null 2>&1 || true
  fi
  # A user icon directory has no index.theme, so the cache is only refreshed
  # where one already exists.
  if [ -f "$data/icons/hicolor/index.theme" ] &&
    command -v gtk-update-icon-cache >/dev/null; then
    gtk-update-icon-cache -f -t "$data/icons/hicolor" >/dev/null 2>&1 || true
  fi
}

install_binary
install_desktop_entry

echo "CutBear installed from the $profile build:"
echo "  $prefix/bin/cutbear"
echo "  $data/applications/cutbear.desktop"
case ":$PATH:" in
  *":$prefix/bin:"*) ;;
  *)
    echo "note: $prefix/bin is not on PATH, so use $prefix/bin/cutbear or its menu entry"
    ;;
esac

if [ "$watch" -eq 1 ]; then
  if ! command -v inotifywait >/dev/null; then
    echo "cutbear: --watch needs inotify-tools (inotifywait)" >&2
    exit 1
  fi
  echo "watching $target_dir for new builds; press Ctrl-C to stop"
  # Cargo finishes a binary either by writing it or by hard-linking it into
  # place, so a new build arrives as close_write, create, or moved_to.
  inotifywait -m -q -e close_write -e create -e moved_to --format '%f' "$target_dir" |
    while read -r name; do
      [ "$name" = "$(basename "$binary")" ] || continue
      install_binary
      printf 'reinstalled build at %s\n' "$(date +%H:%M:%S)"
    done
fi
