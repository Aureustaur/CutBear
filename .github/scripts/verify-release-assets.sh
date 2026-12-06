#!/usr/bin/env bash
set -euo pipefail

directory="${1:?usage: verify-release-assets.sh PUBLISHED_ASSET_DIRECTORY}"
macos_expected="${MACOS_SIGNING_EXPECTED:-false}"
cd "$directory"
shopt -s nullglob

manifests=(SHA256SUMS*.txt)
if [ "${#manifests[@]}" -eq 0 ]; then
  echo "No SHA256SUMS manifest was downloaded." >&2
  exit 1
fi
if [ ! -f SHA256SUMS.txt ]; then
  echo "The combined SHA256SUMS.txt manifest is missing." >&2
  exit 1
fi
per_asset_manifests=(SHA256SUMS-*.txt)
if [ "${#per_asset_manifests[@]}" -eq 0 ]; then
  echo "No per-asset SHA256SUMS-*.txt manifest was downloaded." >&2
  exit 1
fi

for manifest in "${manifests[@]}"; do
  echo "Checking ${manifest}"
  sha256sum --check --strict "$manifest"
done

artifacts=(*.tar.gz *.zip *.deb *.exe)
if [ "${#artifacts[@]}" -eq 0 ]; then
  echo "No release artifacts were downloaded." >&2
  exit 1
fi

for artifact in "${artifacts[@]}"; do
  case "$artifact" in
    *.tar.gz)
      echo "Listing ${artifact}"
      tar -tzf "$artifact" >/dev/null
      ;;
    *.zip)
      echo "Testing ${artifact}"
      unzip -tq "$artifact" >/dev/null
      ;;
    *.deb)
      echo "Inspecting ${artifact}"
      dpkg-deb --info "$artifact" >/dev/null
      dpkg-deb --contents "$artifact" >/dev/null
      ;;
    *.exe)
      echo "Checking installer ${artifact}"
      test -s "$artifact"
      ;;
  esac

  case "$artifact" in
    cutbear-macos-*.zip)
      if unzip -l "$artifact" | grep -q 'CutBear\.app/Contents/_CodeSignature/CodeResources'; then
        echo "The macOS bundle in ${artifact} is signed."
      elif [ "$macos_expected" = "true" ]; then
        echo "${artifact} carries no code signature, but a Developer ID certificate is configured." >&2
        exit 1
      else
        echo "The macOS bundle in ${artifact} is unsigned (no Developer ID certificate is configured)."
      fi
      ;;
  esac

  if ! awk -v name="$artifact" '
    {
      path = $2
      sub(/^\*/, "", path)
      sub(/^release\//, "", path)
      if (path == name) found = 1
    }
    END { exit(found ? 0 : 1) }
  ' SHA256SUMS.txt; then
    echo "${artifact} is not covered by SHA256SUMS.txt." >&2
    exit 1
  fi
done

covered="$(awk 'NF >= 2 { count++ } END { print count + 0 }' SHA256SUMS.txt)"
echo "Verified ${#artifacts[@]} artifact(s), ${#manifests[@]} manifest(s), ${covered} checksum(s)."
